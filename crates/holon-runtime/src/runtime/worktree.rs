use super::{state_mutation::RuntimeMutation, task_state_reducer, *};
use std::ffi::OsString;
#[path = "worktree_cleanup.rs"]
pub(super) mod cleanup;
#[cfg(test)]
pub(crate) use cleanup::cleanup_completion_worktree_for_test;
pub(crate) use cleanup::{cleanup_frozen_worktree, FrozenWorktreeCleanup, ObservedWorktreeCleanup};

use crate::system::{
    file::FileHost, CaptureSpec, ExecutionScopeKind, ProcessEnvPolicy, ProcessHost, ProcessPurpose,
    ProcessRequest, ProgramInvocation, StdioSpec,
};
use crate::types::{WorkspaceProjectionMetadata, WorktreeSession};

#[derive(Debug, Clone)]
pub(crate) struct TaskOwnedWorktreeCleanup {
    pub(super) changed_files: Vec<String>,
    pub(super) status: TaskOwnedWorktreeCleanupStatus,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum VerifiedTaskWorktree {
    Present(PathBuf),
    AlreadyRemoved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskOwnedWorktreeCleanupStatus {
    Cleaned,
    AlreadyRemoved,
    Retained,
    Failed,
}

impl TaskOwnedWorktreeCleanupStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            TaskOwnedWorktreeCleanupStatus::Cleaned => "cleaned",
            TaskOwnedWorktreeCleanupStatus::AlreadyRemoved => "already_removed",
            TaskOwnedWorktreeCleanupStatus::Retained => "retained",
            TaskOwnedWorktreeCleanupStatus::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone)]
struct TaskOwnedWorktreeArtifact {
    worktree_path: PathBuf,
    worktree_branch: String,
    registration: Option<TaskWorktreeRegistration>,
}

#[derive(Debug, Clone)]
struct TaskOwnedWorktreeRemoveOutcome {
    branch_deleted: bool,
    branch_delete_error: Option<String>,
}

/// Creation-time evidence for automatic completion cleanup. Git can reuse
/// the same administrative path when a checkout at the same path is recreated.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct TaskWorktreeGeneration {
    pub(crate) parent_task_id: String,
    pub(crate) child_id: String,
    pub(crate) child_incarnation: u64,
    pub(crate) execution_root_id: String,
    pub(crate) registered_at: chrono::DateTime<chrono::Utc>,
    pub(crate) git_dir: PathBuf,
    pub(crate) nonce: uuid::Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    registration_token: Option<String>,
}

impl TaskWorktreeGeneration {
    pub(super) fn matches_parent_registrar(
        &self,
        artifact: &crate::types::WorktreeArtifactMetadata,
        parent: (&str, u64),
    ) -> bool {
        self.registration_token.is_some() && self.matches_registrar(artifact, parent)
    }

    pub(super) fn matches_registrar(
        &self,
        artifact: &crate::types::WorktreeArtifactMetadata,
        parent: (&str, u64),
    ) -> bool {
        let (registrar, incarnation) = if let Some(token) = self.registration_token.as_ref() {
            if !artifact
                .generation
                .as_ref()
                .is_some_and(|generation| &generation.token == token)
            {
                return false;
            }
            parent
        } else {
            // Before registry-backed spawn, the child itself registered the checkout.
            (self.child_id.as_str(), self.child_incarnation)
        };
        artifact.registered_by_agent_id.as_deref() == Some(registrar)
            && artifact.registered_by_incarnation == Some(incarnation)
    }

    pub(super) fn registration_token(&self) -> Option<&str> {
        self.registration_token.as_deref()
    }

    pub(super) fn matches_task_registration(&self, metadata: &serde_json::Value) -> bool {
        match self.registration_token.as_ref() {
            Some(token) => {
                serde_json::from_value::<TaskWorktreeRegistration>(metadata["registration"].clone())
                    .is_ok_and(|registration| {
                        registration.execution_root_id == self.execution_root_id
                            && &registration.generation_token == token
                    })
            }
            None => metadata["registration"].is_null(),
        }
    }
}

const TASK_WORKTREE_GENERATION_MARKER: &str = "holon-task-worktree-generation";

impl RuntimeHandle {
    async fn ensure_managed_worktrees_supported(&self, surface: &str) -> Result<()> {
        let state = self.agent_state().await?;
        crate::system::ensure_workspace_projection_allowed(
            &crate::system::HostLocalBoundary::from_parts(
                &state.execution_profile,
                state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.projection_kind),
                state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.access_mode),
                state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.execution_root_id.clone()),
            ),
            WorkspaceProjectionKind::GitWorktreeRoot,
            surface,
        )
    }

    pub(crate) async fn prepare_managed_worktree(
        &self,
        branch_name: &str,
    ) -> Result<ManagedWorktreeSeed> {
        self.ensure_managed_worktrees_supported("prepare_managed_worktree")
            .await?;
        let original_cwd = self.workspace_root();
        let original_branch = git_stdout(
            self,
            &original_cwd,
            &["rev-parse", "--abbrev-ref", "HEAD"],
            "failed to determine current git branch",
        )
        .await?;
        if original_branch == "HEAD" {
            return Err(anyhow!(
                "detached HEAD is not supported for git_worktree_root"
            ));
        }

        let repo_name = original_cwd
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("repo");
        let managed_root = original_cwd
            .parent()
            .unwrap_or(original_cwd.as_path())
            .join(format!(".holon-worktrees-{repo_name}"));
        let system = self.system();
        let execution = self
            .effective_execution(ExecutionScopeKind::AgentTurn)
            .await?;
        system
            .create_dir_all(&execution, &managed_root)
            .await
            .context("failed to create managed worktree directory")?;

        let worktree_path = managed_root.join(sanitize_branch_name(branch_name));
        if worktree_path.exists() {
            return Err(anyhow!(
                "managed worktree path already exists: {}",
                worktree_path.display()
            ));
        }

        let output = system
            .run(
                &execution,
                ProcessRequest {
                    program: ProgramInvocation::Argv {
                        program: "git".into(),
                        args: vec![
                            OsString::from("worktree"),
                            OsString::from("add"),
                            OsString::from("-b"),
                            OsString::from(branch_name),
                            worktree_path.as_os_str().to_os_string(),
                        ],
                    },
                    cwd: Some(original_cwd.clone()),
                    env: vec![],
                    env_policy: ProcessEnvPolicy::default(),
                    stdin: StdioSpec::Null,
                    tty: false,
                    capture: CaptureSpec::BOTH,
                    timeout: None,
                    purpose: ProcessPurpose::WorktreeSetup,
                },
            )
            .await
            .context("failed to create git worktree")?;
        if !output.exit_status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(anyhow!("git worktree add failed: {stderr}"));
        }

        Ok(ManagedWorktreeSeed {
            original_cwd,
            original_branch,
            worktree_path,
            worktree_branch: branch_name.to_string(),
            registration: None,
        })
    }

    pub async fn enter_worktree(
        &self,
        original_cwd: PathBuf,
        original_branch: String,
        worktree_path: PathBuf,
        worktree_branch: String,
    ) -> Result<()> {
        self.enter_managed_worktree(ManagedWorktreeSeed {
            original_cwd,
            original_branch,
            worktree_path,
            worktree_branch,
            registration: None,
        })
        .await
    }

    pub(crate) async fn enter_managed_worktree(&self, seed: ManagedWorktreeSeed) -> Result<()> {
        let ManagedWorktreeSeed {
            original_cwd,
            original_branch,
            worktree_path,
            worktree_branch,
            registration,
        } = seed;
        let agent_id = self.agent_id().await?;
        let worktree_session = WorktreeSession {
            original_cwd,
            original_branch,
            worktree_path: worktree_path.clone(),
            worktree_branch,
        };
        let (workspace_id, workspace_anchor) = {
            let guard = self.inner.agent.lock().await;
            let entry = guard
                .state
                .active_workspace_entry
                .as_ref()
                .ok_or_else(|| anyhow!("agent has no active workspace attachment"))?;
            (entry.workspace_id.clone(), entry.workspace_anchor.clone())
        };
        let execution_root_id = match registration.as_ref() {
            Some(registration) => registration.execution_root_id.clone(),
            None => Self::build_execution_root_id(
                &workspace_id,
                WorkspaceProjectionKind::GitWorktreeRoot,
                &worktree_path,
            )?,
        };
        let _checkout_admission = if let Some(bridge) = self.inner.host_bridge.as_ref() {
            Some(bridge.enter_checkout_admission(
                &crate::host_registry::CheckoutFenceTarget::from_root_id_and_path(
                    &execution_root_id,
                    &worktree_path,
                ),
            )?)
        } else {
            None
        };
        if let Some(registration) = registration {
            let entry = self
                .inner
                .runtime_db
                .execution_root_entries()
                .get(&registration.execution_root_id)?
                .context("missing task worktree registration")?;
            let workspace = self
                .workspace_entry_for_use(&workspace_id)
                .await?
                .context("missing task workspace")?;
            anyhow::ensure!(
                entry.removed_at.is_none()
                    && entry.workspace_id == workspace_id
                    && entry.filesystem_path == worktree_path
                    && entry.worktree.as_ref().is_some_and(|artifact| {
                        artifact.removal_intent.is_none()
                            && !super::worktree_evidence::has_legacy_removal_intent(artifact)
                            && artifact.generation.as_ref().is_some_and(|generation| {
                                generation.token == registration.generation_token
                            })
                    }),
                "task worktree registration changed or is being removed before entry"
            );
            super::worktree_evidence::verify_live_generation(&workspace, &entry)?;
        } else if let Some(existing) = self
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&execution_root_id)?
        {
            anyhow::ensure!(
                existing.removed_at.is_none()
                    && existing.worktree.as_ref().is_none_or(|artifact| {
                        artifact.removal_intent.is_none()
                            && !super::worktree_evidence::has_legacy_removal_intent(artifact)
                    }),
                "managed worktree execution root is removed or has pending removal"
            );
        }
        let occupancy = if let Some(bridge) = self.inner.host_bridge.as_ref() {
            bridge
                .acquire_workspace_occupancy(
                    &workspace_id,
                    &execution_root_id,
                    &agent_id,
                    WorkspaceAccessMode::ExclusiveWrite,
                )
                .await?
        } else {
            None
        };

        {
            let mut guard = self.begin_mutation().await?;
            guard.state.active_workspace_entry = Some(ActiveWorkspaceEntry {
                workspace_id: workspace_id.clone(),
                workspace_anchor: workspace_anchor.clone(),
                execution_root_id: execution_root_id.clone(),
                execution_root: worktree_path.clone(),
                projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                access_mode: WorkspaceAccessMode::ExclusiveWrite,
                cwd: worktree_path.clone(),
                occupancy_id: occupancy.as_ref().map(|record| record.occupancy_id.clone()),
                projection_metadata: Some(WorkspaceProjectionMetadata::ManagedWorktree(
                    crate::types::ManagedWorktreeProjectionMetadata {
                        original_cwd: worktree_session.original_cwd.clone(),
                        original_branch: worktree_session.original_branch.clone(),
                        worktree_path: worktree_session.worktree_path.clone(),
                        worktree_branch: worktree_session.worktree_branch.clone(),
                    },
                )),
            });
            guard.state.worktree_session = Some(worktree_session.clone());
            guard.persist_state(&self.inner.storage).await?;
            let boundary = crate::system::HostLocalBoundary::from_parts(
                &guard.state.execution_profile,
                Some(WorkspaceProjectionKind::GitWorktreeRoot),
                Some(WorkspaceAccessMode::ExclusiveWrite),
                Some(execution_root_id.clone()),
            );
            guard
                .append_original_audit_event(AuditEvent::legacy(
                    "worktree_entered",
                    serde_json::json!({
                        "worktree": to_json_value(&worktree_session),
                        "boundary": boundary.audit_metadata(),
                    }),
                ))
                .await?;
        }
        let active = self
            .agent_state()
            .await?
            .active_workspace_entry
            .ok_or_else(|| anyhow!("managed worktree entry disappeared after persistence"))?;
        let existing = self
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&active.execution_root_id)?;
        // The durable registration binds the execution root to the actual Git
        // linked worktree identity so reclamation can later verify the same
        // object before removal (#4770 rule 4). Re-entry preserves an existing
        // registration; a missing one is captured now when the path already
        // holds a usable Git worktree.
        let worktree = match existing.as_ref().and_then(|entry| entry.worktree.as_ref()) {
            Some(worktree) => Some(worktree.clone()),
            None => {
                self.worktree_registration_identity(&worktree_session)
                    .await?
            }
        };
        let entry = crate::runtime::workspace::execution_root_entry_from_active(
            &active,
            existing
                .as_ref()
                .map(|entry| entry.created_at)
                .unwrap_or_else(chrono::Utc::now),
            worktree,
        );
        // A Git root that exists without its durable registration would leak
        // the cleanup responsibility, so a failed registration fails the
        // creation instead of only warning (#4770 rule 4).
        self.inner
            .runtime_db
            .execution_root_entries()
            .upsert(&entry)
            .map_err(|error| {
                anyhow::anyhow!(
                    "failed to register managed worktree execution root {} for agent {}: {error:#}; \
                     git worktree at {} retains an unregistered cleanup responsibility",
                    entry.execution_root_id,
                    agent_id,
                    worktree_session.worktree_path.display()
                )
            })?;

        Ok(())
    }

    /// Called only by the spawn that just created and registered this checkout,
    /// before the child prompt is enqueued. Never reconstruct this from a task path.
    pub(crate) async fn bind_new_task_worktree_generation(
        &self,
        parent: &RuntimeHandle,
        task_id: &str,
        seed: &ManagedWorktreeSeed,
    ) -> Result<serde_json::Value> {
        let active = self
            .agent_state()
            .await?
            .active_workspace_entry
            .context("new task worktree has no active projection")?;
        let entry = self
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&active.execution_root_id)?
            .context("new task worktree has no execution root registration")?;
        let child_id = self.instance_agent_id();
        let child_incarnation = self.instance_incarnation();
        let expected = seed
            .registration
            .as_ref()
            .context("new task worktree has no spawn registration")?;
        let registration = entry
            .worktree
            .filter(|registration| {
                registration.provenance == crate::types::WorktreeProvenance::RuntimeCreated
                    && registration.registered_by_agent_id.as_deref()
                        == Some(parent.instance_agent_id())
                    && registration.registered_by_incarnation == Some(parent.instance_incarnation())
                    && registration
                        .generation
                        .as_ref()
                        .is_some_and(|generation| generation.token == expected.generation_token)
                    && registration.branch.as_deref() == Some(seed.worktree_branch.as_str())
                    && !registration.detached
            })
            .context("new task worktree has no trusted Git registration")?;
        anyhow::ensure!(
            entry.removed_at.is_none()
                && entry.execution_root_id == expected.execution_root_id
                && entry.filesystem_path == seed.worktree_path
                && active.execution_root == seed.worktree_path
                && entry.root_kind == WorkspaceProjectionKind::GitWorktreeRoot,
            "new task worktree registration differs from its spawn"
        );
        let git_dir = registration
            .git_dir
            .context("missing linked Git directory")?;
        let common_dir = registration
            .git_common_dir
            .context("missing Git common directory")?;
        anyhow::ensure!(
            git_dir.parent() == Some(common_dir.join("worktrees").as_path()),
            "new task worktree does not have a linked Git administrative directory"
        );
        let generation = TaskWorktreeGeneration {
            parent_task_id: task_id.to_owned(),
            child_id: child_id.to_owned(),
            child_incarnation,
            execution_root_id: entry.execution_root_id,
            registered_at: entry.created_at,
            git_dir,
            nonce: uuid::Uuid::new_v4(),
            registration_token: Some(expected.generation_token.clone()),
        };
        use std::io::Write;
        let mut marker = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(generation.git_dir.join(TASK_WORKTREE_GENERATION_MARKER))
            .context("could not create new task worktree generation marker")?;
        marker.write_all(generation.nonce.to_string().as_bytes())?;
        marker.sync_all()?;
        Ok(serde_json::to_value(generation)?)
    }

    pub(super) async fn verify_task_worktree_generation(
        &self,
        generation: &TaskWorktreeGeneration,
        metadata: &serde_json::Value,
    ) -> Result<VerifiedTaskWorktree> {
        let entry = self
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&generation.execution_root_id)?
            .context("task worktree registration is missing")?;
        let registration = entry
            .worktree
            .context("task worktree Git registration is missing")?;
        anyhow::ensure!(
            generation.matches_task_registration(metadata)
                && generation.matches_registrar(
                    &registration,
                    (self.instance_agent_id(), self.instance_incarnation()),
                ),
            "task worktree registrar or registry generation changed"
        );
        let path = Path::new(
            metadata["worktree_path"]
                .as_str()
                .context("missing task worktree path")?,
        );
        let origin = PathBuf::from(
            metadata["original_cwd"]
                .as_str()
                .context("missing original task cwd")?,
        );
        let branch = metadata["worktree_branch"]
            .as_str()
            .context("missing task worktree branch")?;
        let common = registration
            .git_common_dir
            .context("missing Git common directory")?;
        anyhow::ensure!(
            entry.removed_at.is_none()
                && entry.root_kind == WorkspaceProjectionKind::GitWorktreeRoot
                && entry.created_at == generation.registered_at
                && entry.filesystem_path == path
                && registration.provenance == crate::types::WorktreeProvenance::RuntimeCreated
                && registration.branch.as_deref() == Some(branch)
                && registration.branch_ref.as_deref()
                    == Some(format!("refs/heads/{branch}").as_str())
                && registration.git_dir.as_deref() == Some(generation.git_dir.as_path())
                && !registration.detached
                && generation.git_dir.parent() == Some(common.join("worktrees").as_path()),
            "task worktree registration no longer matches its generation"
        );
        anyhow::ensure!(
            !origin.starts_with(path),
            "original cwd is inside the task worktree"
        );
        if path_is_absent(path)? {
            self.prove_task_worktree_already_removed(
                path,
                branch,
                &generation.git_dir,
                &common,
                &origin,
            )
            .await?;
            return Ok(VerifiedTaskWorktree::AlreadyRemoved);
        }
        anyhow::ensure!(
            std::fs::canonicalize(path)? == path,
            "task worktree path changed"
        );
        for (cwd, flag, expected) in [
            (path, "--git-dir", generation.git_dir.as_path()),
            (path, "--git-common-dir", common.as_path()),
            (origin.as_path(), "--git-common-dir", common.as_path()),
        ] {
            let actual = PathBuf::from(
                git_stdout(
                    self,
                    cwd,
                    &["rev-parse", flag],
                    "could not revalidate the task worktree",
                )
                .await?,
            );
            let actual = if actual.is_absolute() {
                actual
            } else {
                cwd.join(actual)
            };
            anyhow::ensure!(
                std::fs::canonicalize(actual)? == expected,
                "checkout no longer belongs to the task worktree's registered Git repository"
            );
        }
        let marker = generation.git_dir.join(TASK_WORKTREE_GENERATION_MARKER);
        anyhow::ensure!(
            std::fs::symlink_metadata(&marker)?.is_file()
                && std::fs::read(&marker)? == generation.nonce.to_string().as_bytes(),
            "task worktree generation marker changed"
        );
        Ok(VerifiedTaskWorktree::Present(origin))
    }

    async fn prove_task_worktree_already_removed(
        &self,
        path: &Path,
        branch: &str,
        git_dir: &Path,
        common: &Path,
        origin: &Path,
    ) -> Result<()> {
        let parent = path.parent().context("missing task worktree parent")?;
        anyhow::ensure!(
            std::fs::canonicalize(parent)? == parent,
            "task worktree parent no longer resolves to its recorded path"
        );
        let worktrees_dir = common.join("worktrees");
        anyhow::ensure!(
            std::fs::canonicalize(common)? == common
                && (path_is_absent(&worktrees_dir)?
                    || std::fs::symlink_metadata(&worktrees_dir)?.is_dir())
                && path_is_absent(git_dir)?,
            "recorded Git common directory changed or task Git directory is still registered"
        );
        let actual = PathBuf::from(
            git_stdout(
                self,
                origin,
                &["rev-parse", "--git-common-dir"],
                "could not revalidate the task repository",
            )
            .await?,
        );
        anyhow::ensure!(
            std::fs::canonicalize(if actual.is_absolute() {
                actual
            } else {
                origin.join(actual)
            })? == common,
            "original cwd is no longer in the task worktree's recorded repository"
        );
        let common_arg = common
            .to_str()
            .context("recorded Git common directory is not UTF-8")?;
        let output = git_output(
            self,
            origin,
            &["--git-dir", common_arg, "worktree", "list", "--porcelain"],
            "could not list the recorded repository's worktrees",
        )
        .await?;
        anyhow::ensure!(
            output.stderr.is_empty(),
            "Git worktree listing reported a warning"
        );
        let listing =
            std::str::from_utf8(&output.stdout).context("Git worktree listing is not UTF-8")?;
        // Older supported Git versions do not have `worktree list -z`.
        // Refuse ambiguous line-based output rather than guessing a path.
        anyhow::ensure!(
            !path
                .to_str()
                .context("task worktree path is not UTF-8")?
                .contains(['\r', '\n']),
            "task worktree path cannot be verified in the Git worktree listing"
        );
        let listing = listing
            .strip_suffix("\n\n")
            .context("incomplete Git worktree listing")?;
        let branch_entry = format!("branch refs/heads/{branch}");
        for record in listing.split("\n\n") {
            let mut fields = record.split('\n');
            let listed_path = fields
                .next()
                .and_then(|field| field.strip_prefix("worktree "))
                .map(Path::new)
                .filter(|path| path.is_absolute())
                .context("Git worktree entry has no absolute path")?;
            let head = fields
                .next()
                .context("missing Git worktree HEAD or bare designation")?;
            anyhow::ensure!(
                head == "bare" || head.starts_with("HEAD "),
                "Git worktree entry has no HEAD or bare designation"
            );
            anyhow::ensure!(
                listed_path != path
                    && !std::fs::canonicalize(listed_path).is_ok_and(|actual| actual == path)
                    && !fields.any(|field| field == branch_entry),
                "Git still lists the task worktree path or branch"
            );
        }
        anyhow::ensure!(
            std::fs::canonicalize(parent)? == parent
                && path_is_absent(path)?
                && path_is_absent(git_dir)?,
            "task worktree or Git directory reappeared during verification"
        );
        Ok(())
    }

    /// Capture the durable Git identity of a freshly created managed worktree
    /// for the execution-root registration (#4770 rule 4).
    pub(super) async fn worktree_registration_identity(
        &self,
        session: &WorktreeSession,
    ) -> Result<Option<crate::types::WorktreeArtifactMetadata>> {
        let path = &session.worktree_path;
        let Ok(git_dir_text) = git_stdout(
            self,
            path,
            &["rev-parse", "--git-dir"],
            "failed to resolve managed worktree git dir",
        )
        .await
        else {
            // A path that is not a usable Git worktree (for example a plain
            // projection directory) carries no Git identity to register. It is
            // not registered as owned, so reclamation still refuses to remove
            // it rather than inferring ownership from the path (#4770 rules 2, 5).
            return Ok(None);
        };
        let Ok(git_common_dir_text) = git_stdout(
            self,
            path,
            &["rev-parse", "--git-common-dir"],
            "failed to resolve managed worktree git common dir",
        )
        .await
        else {
            return Ok(None);
        };
        let Ok(head) = git_stdout(
            self,
            path,
            &["rev-parse", "HEAD"],
            "failed to resolve managed worktree head",
        )
        .await
        else {
            return Ok(None);
        };
        let normalize = |text: String| {
            crate::system::workspace::normalize_path(&if Path::new(&text).is_absolute() {
                PathBuf::from(text)
            } else {
                path.join(text)
            })
        };
        let agent_id = self.agent_id().await?;
        let common_dir = normalize(git_common_dir_text)?;
        let git_dir = normalize(git_dir_text)?;
        let generation = super::worktree_evidence::capture_generation(path, &common_dir, &git_dir)?;
        Ok(Some(crate::types::WorktreeArtifactMetadata {
            provenance: crate::types::WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: Some(agent_id.clone()),
            registered_by_incarnation: Some(self.instance_incarnation()),
            authorized_agent_ids: vec![agent_id],
            branch: Some(session.worktree_branch.clone()),
            branch_ref: Some(format!("refs/heads/{}", session.worktree_branch)),
            head_commit: Some(head),
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            git_common_dir: Some(common_dir),
            git_dir: Some(git_dir),
            generation: Some(generation),
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }))
    }

    pub async fn exit_worktree(&self, original_cwd: PathBuf, removed: bool) -> Result<()> {
        let occupancy_id = {
            let mut guard = self.begin_mutation().await?;
            let session = guard.state.worktree_session.take();
            if session.is_none() {
                return Err(anyhow!("no active managed worktree to exit"));
            }
            let occupancy_id = guard
                .state
                .active_workspace_entry
                .as_ref()
                .and_then(|entry| entry.occupancy_id.clone());
            if let Some(entry) = guard.state.active_workspace_entry.clone() {
                // Restore to original workspace before worktree
                let execution_root_id = Self::build_execution_root_id(
                    &entry.workspace_id,
                    WorkspaceProjectionKind::CanonicalRoot,
                    &original_cwd,
                )?;
                guard.state.active_workspace_entry = Some(ActiveWorkspaceEntry {
                    workspace_id: entry.workspace_id,
                    workspace_anchor: original_cwd.clone(),
                    execution_root_id,
                    execution_root: original_cwd.clone(),
                    projection_kind: WorkspaceProjectionKind::CanonicalRoot,
                    access_mode: WorkspaceAccessMode::SharedRead,
                    cwd: original_cwd.clone(),
                    occupancy_id: None,
                    projection_metadata: None,
                });
            }
            guard.persist_state(&self.inner.storage).await?;
            guard
                .append_original_audit_event(AuditEvent::legacy(
                    "worktree_exited",
                    serde_json::json!({
                        "worktree_path": session.as_ref().map(|worktree| &worktree.worktree_path),
                        "worktree_branch": session.as_ref().map(|worktree| &worktree.worktree_branch),
                        "removed": removed,
                    }),
                ))
                .await?;
            occupancy_id
        };
        // The caller's `removed` observation is audit information only. The
        // removal transaction owns the exact-generation registry tombstone.
        if let Some(occupancy_id) = occupancy_id.as_deref() {
            if let Some(bridge) = self.inner.host_bridge.as_ref() {
                let _ = bridge.release_workspace_occupancy(occupancy_id).await?;
            }
        }

        Ok(())
    }

    pub(super) async fn record_task_owned_worktree_metadata(
        &self,
        task_id: &str,
        seed: &ManagedWorktreeSeed,
    ) -> Result<()> {
        let mut mutation = self.begin_mutation().await?;
        let mut capture = super::resident_task::TaskCaptureRequest::current();
        capture
            .required_keys
            .insert(super::resident_task::TaskKey::new(
                super::resident_task::TaskFamily::Task,
                task_id,
            ));
        mutation.prepare_owner_task_request(&capture).await?;
        let selected = mutation.capture_tasks(&capture)?;
        let fact = selected
            .lookup(&super::resident_task::TaskKey::new(
                super::resident_task::TaskFamily::Task,
                task_id,
            ))?
            .context("worktree Task producer missing")?;
        let super::resident_task::CanonicalTaskFact::Task(task) = &fact.fact else {
            anyhow::bail!("worktree Task producer selected another family")
        };
        let task = task.clone();
        let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
        if let Some(detail) = detail.as_object_mut() {
            detail.insert("workspace_mode".into(), serde_json::json!("worktree"));
            detail.insert("task_status".into(), serde_json::json!("running"));
            detail.insert("worktree".into(), seed.task_worktree_detail());
        }
        let status = if matches!(task.status, TaskStatus::Queued) {
            TaskStatus::Running
        } else {
            task.status
        };
        let updated = TaskRecord {
            detail: Some(detail),
            status,
            updated_at: chrono::Utc::now(),
            ..task
        };
        let audit = AuditEvent::legacy(
            "task_worktree_metadata_recorded",
            serde_json::json!({
                "task_id": task_id,
                "worktree_path": seed.worktree_path,
                "worktree_branch": seed.worktree_branch,
            }),
        );
        drop(mutation);
        self.apply_task_transition(
            task_state_reducer::TaskTransition::new(&updated, "task_status_updated")
                .with_audit_evidence(&audit),
        )
        .await?;
        Ok(())
    }

    pub(super) async fn cleanup_original_control_worktree_in_detail(
        &self,
        task_id: &str,
        detail: &mut serde_json::Value,
        reason: &str,
    ) -> Result<Option<cleanup::ObservedOriginalControlCleanup>> {
        let Some(worktree) = detail.get_mut("worktree") else {
            return Ok(None);
        };
        let reason = if reason == "agent_deleted"
            || worktree["cleanup_reason"].as_str() == Some("agent_deleted")
            || cleanup::original_task_deletion_fenced(self, task_id)?
        {
            "agent_deleted"
        } else {
            reason
        };
        cleanup::cleanup_original_control_metadata(self, task_id, worktree, reason)
            .await
            .map(Some)
    }
    pub async fn summarize_worktree_tasks(&self) -> Result<String> {
        let tasks = self.latest_task_records().await?;
        let worktree_tasks: Vec<_> = tasks
            .iter()
            .filter(|task| task.is_worktree_child_agent_task())
            .collect();

        if worktree_tasks.is_empty() {
            return Ok("No worktree tasks found.".to_string());
        }

        let messages = self.inner.storage.read_recent_messages(200)?;
        let mut summary_lines = Vec::new();

        summary_lines.push("=".repeat(60));
        summary_lines.push("Worktree Task Summary".to_string());
        summary_lines.push(format!("Total tasks: {}", worktree_tasks.len()));
        summary_lines.push("=".repeat(60));
        summary_lines.push(String::new());

        let mut completed = Vec::new();
        let mut failed = Vec::new();
        let mut running = Vec::new();
        let mut queued = Vec::new();

        for task in &worktree_tasks {
            match task.status {
                TaskStatus::Completed => completed.push(task),
                TaskStatus::Failed | TaskStatus::Interrupted => failed.push(task),
                TaskStatus::Running | TaskStatus::Cancelling => running.push(task),
                TaskStatus::Queued => queued.push(task),
                TaskStatus::Cancelled => {}
            }
        }

        let format_task = |task: &&TaskRecord| -> String {
            let task_id = &task.id;
            let task_summary = task.summary.as_deref().unwrap_or("(no summary)");

            let worktree_info = task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("worktree").cloned())
                .or_else(|| {
                    messages
                        .iter()
                        .find(|msg| {
                            matches!(msg.kind, MessageKind::TaskResult)
                                && msg
                                    .metadata
                                    .as_ref()
                                    .and_then(|m| m.get("task_id"))
                                    .and_then(|id| id.as_str())
                                    == Some(task_id)
                        })
                        .and_then(|msg| msg.metadata.as_ref())
                        .and_then(|m| m.get("worktree").cloned())
                });

            let mut lines = Vec::new();
            lines.push(format!("Task ID: {}", task_id));
            lines.push(format!("Summary: {}", task_summary));

            if let Some(worktree) = worktree_info {
                if let Some(path) = worktree.get("worktree_path").and_then(|v| v.as_str()) {
                    lines.push(format!("Worktree path: {}", path));
                }
                if let Some(branch) = worktree.get("worktree_branch").and_then(|v| v.as_str()) {
                    lines.push(format!("Branch: {}", branch));
                }
                if let Some(changed) = worktree.get("changed_files").and_then(|v| v.as_array()) {
                    let changed_files: Vec<_> = changed.iter().filter_map(|v| v.as_str()).collect();
                    if changed_files.is_empty() {
                        lines.push("Changed files: none".to_string());
                    } else {
                        lines.push(format!("Changed files: {}", changed_files.join(", ")));
                    }
                }
                if let Some(retained) = worktree
                    .get("retained_for_review")
                    .and_then(|v| v.as_bool())
                {
                    if retained {
                        lines.push("Status: Worktree retained for review".to_string());
                    }
                }
                if let Some(cleaned) = worktree.get("auto_cleaned_up").and_then(|v| v.as_bool()) {
                    if cleaned {
                        lines.push("Status: Worktree auto-cleaned".to_string());
                    }
                }
                if let Some(status) = worktree.get("cleanup_status").and_then(|v| v.as_str()) {
                    lines.push(format!("Cleanup status: {}", status));
                }
                if let Some(reason) = worktree.get("cleanup_reason").and_then(|v| v.as_str()) {
                    lines.push(format!("Cleanup reason: {}", reason));
                }
            }

            lines.join("\n  ")
        };

        if !completed.is_empty() {
            summary_lines.push(format!("Completed Tasks ({})", completed.len()));
            summary_lines.push("-".repeat(40));
            for task in completed {
                summary_lines.push(format!("  {}", format_task(task)));
                summary_lines.push(String::new());
            }
        }

        if !failed.is_empty() {
            summary_lines.push(format!("Failed Tasks ({})", failed.len()));
            summary_lines.push("-".repeat(40));
            for task in failed {
                summary_lines.push(format!("  {}", format_task(task)));
                summary_lines.push(String::new());
            }
        }

        if !running.is_empty() {
            summary_lines.push(format!("Running Tasks ({})", running.len()));
            summary_lines.push("-".repeat(40));
            for task in running {
                summary_lines.push(format!("  {}", format_task(task)));
                summary_lines.push(String::new());
            }
        }

        if !queued.is_empty() {
            summary_lines.push(format!("Queued Tasks ({})", queued.len()));
            summary_lines.push("-".repeat(40));
            for task in queued {
                summary_lines.push(format!("  {}", format_task(task)));
                summary_lines.push(String::new());
            }
        }

        summary_lines.push("=".repeat(60));
        summary_lines.push("Review Guidance:".to_string());
        summary_lines.push("- Inspect worktrees with changes to evaluate approaches".to_string());
        summary_lines
            .push("- Use 'git worktree remove <path>' to discard unwanted attempts".to_string());
        summary_lines.push("- Use 'git diff <worktree-path>' to see detailed changes".to_string());
        summary_lines.push("=".repeat(60));

        Ok(summary_lines.join("\n"))
    }
}
pub(super) fn format_worktree_task_result(result: &WorktreeSubagentResult) -> String {
    let mut lines = Vec::new();
    let cleaned = result.text.trim();
    if !cleaned.is_empty() {
        lines.push(cleaned.to_string());
    }
    lines.push(format!("Worktree path: {}", result.worktree_path.display()));
    lines.push(format!("Worktree branch: {}", result.worktree_branch));
    if result.changed_files.is_empty() {
        lines.push("Changed files: none".to_string());
    } else {
        lines.push(format!(
            "Changed files: {}",
            result.changed_files.join(", ")
        ));
    }
    lines.join("\n")
}

pub(crate) fn format_worktree_task_summary(
    tasks: &[TaskRecord],
    messages: &[MessageEnvelope],
) -> String {
    let worktree_tasks: Vec<_> = tasks
        .iter()
        .filter(|task| task.is_worktree_child_agent_task())
        .collect();

    if worktree_tasks.is_empty() {
        return "No worktree tasks found.".to_string();
    }

    let mut summary_lines = Vec::new();
    summary_lines.push("=".repeat(60));
    summary_lines.push("Worktree Task Summary".to_string());
    summary_lines.push(format!("Total tasks: {}", worktree_tasks.len()));
    summary_lines.push("=".repeat(60));
    summary_lines.push(String::new());

    let mut completed = Vec::new();
    let mut failed = Vec::new();
    let mut running = Vec::new();
    let mut queued = Vec::new();
    for task in &worktree_tasks {
        match task.status {
            TaskStatus::Completed => completed.push(task),
            TaskStatus::Failed | TaskStatus::Interrupted => failed.push(task),
            TaskStatus::Running | TaskStatus::Cancelling => running.push(task),
            TaskStatus::Queued => queued.push(task),
            TaskStatus::Cancelled => {}
        }
    }

    let format_task = |task: &&TaskRecord| -> String {
        let task_id = &task.id;
        let task_summary = task.summary.as_deref().unwrap_or("(no summary)");
        let worktree_info = task
            .detail
            .as_ref()
            .and_then(|detail| detail.get("worktree").cloned())
            .or_else(|| {
                messages
                    .iter()
                    .find(|msg| {
                        matches!(msg.kind, MessageKind::TaskResult)
                            && msg
                                .metadata
                                .as_ref()
                                .and_then(|m| m.get("task_id"))
                                .and_then(|id| id.as_str())
                                == Some(task_id)
                    })
                    .and_then(|msg| msg.metadata.as_ref())
                    .and_then(|m| m.get("worktree").cloned())
            });
        let mut lines = Vec::new();
        lines.push(format!("Task ID: {}", task_id));
        lines.push(format!("Summary: {}", task_summary));
        if let Some(worktree) = worktree_info {
            if let Some(path) = worktree.get("worktree_path").and_then(|v| v.as_str()) {
                lines.push(format!("Worktree path: {}", path));
            }
            if let Some(branch) = worktree.get("worktree_branch").and_then(|v| v.as_str()) {
                lines.push(format!("Branch: {}", branch));
            }
            if let Some(changed) = worktree.get("changed_files").and_then(|v| v.as_array()) {
                let changed_files: Vec<_> = changed.iter().filter_map(|v| v.as_str()).collect();
                if changed_files.is_empty() {
                    lines.push("Changed files: none".to_string());
                } else {
                    lines.push(format!("Changed files: {}", changed_files.join(", ")));
                }
            }
            if let Some(retained) = worktree
                .get("retained_for_review")
                .and_then(|v| v.as_bool())
            {
                if retained {
                    lines.push("Status: Worktree retained for review".to_string());
                }
            }
            if let Some(cleaned) = worktree.get("auto_cleaned_up").and_then(|v| v.as_bool()) {
                if cleaned {
                    lines.push("Status: Worktree auto-cleaned".to_string());
                }
            }
            if let Some(status) = worktree.get("cleanup_status").and_then(|v| v.as_str()) {
                lines.push(format!("Cleanup status: {}", status));
            }
            if let Some(reason) = worktree.get("cleanup_reason").and_then(|v| v.as_str()) {
                lines.push(format!("Cleanup reason: {}", reason));
            }
        }
        lines.join("\n  ")
    };

    if !completed.is_empty() {
        summary_lines.push(format!("Completed Tasks ({})", completed.len()));
        summary_lines.push("-".repeat(40));
        for task in completed {
            summary_lines.push(format!("  {}", format_task(task)));
            summary_lines.push(String::new());
        }
    }
    if !failed.is_empty() {
        summary_lines.push(format!("Failed Tasks ({})", failed.len()));
        summary_lines.push("-".repeat(40));
        for task in failed {
            summary_lines.push(format!("  {}", format_task(task)));
            summary_lines.push(String::new());
        }
    }
    if !running.is_empty() {
        summary_lines.push(format!("Running Tasks ({})", running.len()));
        summary_lines.push("-".repeat(40));
        for task in running {
            summary_lines.push(format!("  {}", format_task(task)));
            summary_lines.push(String::new());
        }
    }
    if !queued.is_empty() {
        summary_lines.push(format!("Queued Tasks ({})", queued.len()));
        summary_lines.push("-".repeat(40));
        for task in queued {
            summary_lines.push(format!("  {}", format_task(task)));
            summary_lines.push(String::new());
        }
    }
    summary_lines.push("=".repeat(60));
    summary_lines.push("Review Guidance:".to_string());
    summary_lines.push("- Inspect worktrees with changes to evaluate approaches".to_string());
    summary_lines
        .push("- Use 'git worktree remove <path>' to discard unwanted attempts".to_string());
    summary_lines.push("- Use 'git diff <worktree-path>' to see detailed changes".to_string());
    summary_lines.push("=".repeat(60));
    summary_lines.join("\n")
}

impl RuntimeMutation {
    /// The caller persists this detail with its task transition.
    pub(super) async fn retain_task_owned_worktree_for_target_deletion_in_detail(
        &mut self,
        task_id: &str,
        detail: &mut serde_json::Value,
    ) -> Result<Option<TaskOwnedWorktreeCleanup>> {
        let Some(worktree) = detail.get_mut("worktree") else {
            return Ok(None);
        };
        let (cleanup, audit) = cleanup::retain_deleted_target_metadata(task_id, worktree)?;
        self.append_original_audit_event(audit).await?;
        Ok(Some(cleanup))
    }
}

fn parse_task_owned_worktree_artifact(
    worktree: &serde_json::Value,
) -> Result<TaskOwnedWorktreeArtifact> {
    let worktree_path = worktree
        .get("worktree_path")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("task-owned worktree metadata missing worktree_path"))?;
    let worktree_branch = worktree
        .get("worktree_branch")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("task-owned worktree metadata missing worktree_branch"))?;
    Ok(TaskOwnedWorktreeArtifact {
        worktree_path: PathBuf::from(worktree_path),
        worktree_branch: worktree_branch.to_string(),
        registration: worktree
            .get("registration")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .flatten(),
    })
}

fn changed_files_from_metadata(worktree: &serde_json::Value) -> Vec<String> {
    worktree
        .get("changed_files")
        .and_then(|value| value.as_array())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

async fn git_stdout(
    runtime: &RuntimeHandle,
    cwd: &Path,
    args: &[&str],
    context: &str,
) -> Result<String> {
    let output = git_output(runtime, cwd, args, context).await?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn path_is_absent(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("could not inspect {}", path.display())),
    }
}

async fn git_output(
    runtime: &RuntimeHandle,
    cwd: &Path,
    args: &[&str],
    context: &str,
) -> Result<holon_system::ProcessResult> {
    let system = runtime.system();
    let execution = runtime
        .effective_execution(ExecutionScopeKind::AgentTurn)
        .await?;
    let output = system
        .run(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Argv {
                    program: "git".into(),
                    args: args.iter().map(OsString::from).collect(),
                },
                cwd: Some(cwd.to_path_buf()),
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::InternalGit,
            },
        )
        .await
        .with_context(|| context.to_string())?;
    if !output.exit_status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(anyhow!("{context}: {stderr}"));
    }
    Ok(output)
}

fn sanitize_branch_name(branch_name: &str) -> PathBuf {
    PathBuf::from(branch_name.replace(['/', '\\', ' '], "-"))
}
