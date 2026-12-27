use super::worktree_evidence::CurrentCheckout;
use super::*;

use futures_util::stream::{self, StreamExt};
use std::ffi::OsString;

use super::workspace_git_cache::{
    CachedWorktreeStatus, WorkspaceInventoryKey, WorkspaceStateGitCache, WorktreeStatusKey,
    DISPLAY_GIT_COMMAND_TIMEOUT, MAX_CONCURRENT_WORKTREE_INSPECTIONS,
};
use crate::diagnostics::attribution;
use crate::runtime_error::RuntimeError;
use crate::system::{
    CaptureSpec, ProcessEnvPolicy, ProcessHost, ProcessPurpose, ProcessRequest, ProgramInvocation,
    StdioSpec, WorkspaceView,
};
use crate::tool::error::LifecycleRejection;
use crate::types::{
    AttachWorkspaceResult, CreateWorktreeResult, DetachWorkspaceResult, ExecutionRootEntry,
    RemoveWorktreeResult, SwitchWorkspaceResult, WorkspaceActiveProjection, WorkspaceCapabilities,
    WorkspaceRootUsageView, WorkspaceStateOptions, WorkspaceStateResult, WorktreeArtifactMetadata,
    WorktreeAvailability, WorktreeCleanupEvidence, WorktreeProvenance,
    WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE,
};

#[cfg(all(test, holon_lib_test_shard = "a"))]
tokio::task_local! {
    pub(super) static BEFORE_REMOVAL_RECHECK: Box<dyn Fn(&ExecutionRootEntry) + Send + Sync>;
}

#[derive(Debug, Clone)]
pub enum WorkspaceSwitchTarget {
    WorkspaceId(String),
    ExecutionRootId(String),
    Path(PathBuf),
}

/// Optional intent and exclusivity parameters accepted by `SwitchWorkspace`
/// and control-plane workspace switch requests (#5844).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceSwitchAccessRequest {
    pub intent: Option<crate::system::WorkspaceUsageIntent>,
    pub exclusive: Option<bool>,
    pub legacy_access_mode: Option<WorkspaceAccessMode>,
}

impl WorkspaceSwitchAccessRequest {
    /// Reject explicit exclusivity requests or conflicting legacy read/write
    /// parameters before any state mutation or target lookup.
    pub fn validate_before_mutation(&self) -> Result<()> {
        if self.exclusive == Some(true) {
            return Err(RuntimeError::validation(
                "exclusivity_not_supported",
                format!(
                    "exclusive workspace access is not supported: {WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE}"
                ),
            )
            .into());
        }
        if self.legacy_access_mode == Some(WorkspaceAccessMode::ExclusiveWrite) {
            return Err(RuntimeError::validation(
                "exclusivity_not_supported",
                format!(
                    "access_mode `exclusive_write` is not supported: {WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE}"
                ),
            )
            .into());
        }
        if self.legacy_access_mode == Some(WorkspaceAccessMode::SharedRead)
            && self.intent == Some(crate::system::WorkspaceUsageIntent::Write)
        {
            return Err(RuntimeError::validation(
                "conflicting_workspace_intent",
                "cannot combine legacy `shared_read` with write intent; use `intent: \"write\"` with `exclusive: false` for non-exclusive writes or omit write intent for read-only access",
            )
            .into());
        }
        Ok(())
    }

    pub fn resolve_intent(
        &self,
        default_intent: crate::system::WorkspaceUsageIntent,
    ) -> Result<crate::system::WorkspaceUsageIntent> {
        self.validate_before_mutation()?;
        if self.legacy_access_mode == Some(WorkspaceAccessMode::SharedRead) {
            return Ok(crate::system::WorkspaceUsageIntent::Read);
        }
        Ok(self.intent.unwrap_or(default_intent))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingWorktreePolicy {
    Reuse,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeBranchPolicy {
    Keep,
    DeleteIfMerged,
}

#[derive(Debug, Clone)]
struct GitCommandOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GitWorktreeRecord {
    pub(crate) path: PathBuf,
    pub(crate) head: Option<String>,
    pub(crate) branch_ref: Option<String>,
    pub(crate) detached: bool,
    pub(crate) locked: Option<String>,
}

impl RuntimeHandle {
    pub(crate) fn workspace_state_git_cache(&self) -> &Arc<WorkspaceStateGitCache> {
        &self.inner.workspace_state_git_cache
    }

    /// Control-plane workspace state read, aligned with the `GetWorkspaceState`
    /// built-in tool. Exposed for the HTTP control surface and CLI.
    pub async fn workspace_state(&self) -> Result<WorkspaceStateResult> {
        self.workspace_state_with_options(WorkspaceStateOptions::default())
            .await
    }

    /// Control-plane workspace state read with explicit tombstones, opt-in live
    /// `git status`, or display-cache refresh options (#5981).
    pub async fn workspace_state_with_options(
        &self,
        options: WorkspaceStateOptions,
    ) -> Result<WorkspaceStateResult> {
        self.workspace_state_result_with_options(options).await
    }

    /// Control-plane workspace switch, aligned with the `SwitchWorkspace`
    /// built-in tool. `operator_instruction` reflects the authenticated
    /// control-plane principal, never a declared caller agent, so peer
    /// callers observe the same admission and business effects.
    pub async fn switch_workspace(
        &self,
        target: WorkspaceSwitchTarget,
        requested_cwd: Option<PathBuf>,
        operator_instruction: bool,
    ) -> Result<SwitchWorkspaceResult> {
        self.switch_workspace_with_access(
            target,
            requested_cwd,
            WorkspaceSwitchAccessRequest::default(),
            operator_instruction,
        )
        .await
    }

    /// Control-plane workspace switch with explicit non-exclusive intent or
    /// legacy access_mode validation.
    pub async fn switch_workspace_with_access(
        &self,
        target: WorkspaceSwitchTarget,
        requested_cwd: Option<PathBuf>,
        access: WorkspaceSwitchAccessRequest,
        operator_instruction: bool,
    ) -> Result<SwitchWorkspaceResult> {
        self.switch_workspace_target_with_access_and_project_recovery(
            target,
            requested_cwd,
            access,
            operator_instruction,
        )
        .await
    }

    /// Control-plane registered-worktree removal, aligned with the
    /// `RemoveWorktree` built-in tool. Exactly one selector must be set; the
    /// registered-worktree validation and unmerged-branch protection of the
    /// shared removal path apply unchanged.
    pub async fn remove_worktree(
        &self,
        execution_root_id: Option<&str>,
        path: Option<&Path>,
        return_to: Option<&str>,
        branch_policy: WorktreeBranchPolicy,
        merged_into: Option<&str>,
    ) -> Result<RemoveWorktreeResult> {
        self.remove_registered_worktree_selector(
            execution_root_id,
            path,
            return_to,
            branch_policy,
            merged_into,
        )
        .await
    }

    pub(crate) async fn ensure_project_execution_root_available(
        &self,
        requested_workdir: Option<&str>,
        resolved_workdir: Option<&Path>,
        always_targets_active_root: bool,
    ) -> Result<()> {
        let _guard = self
            .admit_project_execution_root(
                requested_workdir,
                resolved_workdir,
                always_targets_active_root,
                "execution_preflight",
                crate::system::WorkspaceUsageIntent::Read,
            )
            .await?;
        Ok(())
    }

    /// Admit a project execution targeting a registered linked worktree under
    /// the per-real-checkout fence (including symlink aliases).
    ///
    /// Rejects immediately if a destructive cleanup lease is active or if the
    /// target root is removed, has a pending removal intent, or fails live
    /// verification. When admitted on a linked worktree, registers a live
    /// `WorkspaceExecutionObservation` that protects the checkout even if the
    /// agent switches roots while the execution is still running or cancelling.
    pub(crate) async fn admit_project_execution_root(
        &self,
        requested_workdir: Option<&str>,
        resolved_workdir: Option<&Path>,
        always_targets_active_root: bool,
        execution_kind: &str,
        intent: crate::system::WorkspaceUsageIntent,
    ) -> Result<Option<crate::host_registry::CheckoutExecutionGuard>> {
        let state = self.agent_state().await?;

        // 1. After missing-root fallback to AgentHome, refuse implicit default-cwd
        //    or old-root project commands instead of silently executing in AgentHome.
        if let Some(notice) = state.projection_recovery_notice.as_ref().filter(|_| {
            state.active_workspace_entry.as_ref().is_some_and(|entry| {
                entry.workspace_id == crate::types::agent_home_workspace_id(&state.id)
            })
        }) {
            let targets_unavailable = always_targets_active_root
                || requested_workdir.is_none()
                || requested_workdir.is_some_and(|value| !Path::new(value).is_absolute())
                || resolved_workdir.is_some_and(|dir| {
                    super::workspace::path_matches_checkout(dir, &notice.old_execution_root)
                });
            if targets_unavailable {
                let root = self
                    .inner
                    .runtime_db
                    .execution_root_entries()
                    .get(&notice.old_execution_root_id)?;
                let workspace_id = notice
                    .old_workspace_id
                    .as_deref()
                    .or_else(|| root.as_ref().map(|entry| entry.workspace_id.as_str()));
                let workspace = match workspace_id {
                    Some(id) => self.workspace_entry_for_use(id).await?,
                    None => None,
                };
                let status = if root
                    .as_ref()
                    .is_some_and(|entry| entry.removed_at.is_some())
                {
                    "removed"
                } else {
                    "unavailable"
                };
                let reason = notice
                    .unavailable_reason
                    .as_deref()
                    .unwrap_or("directory_missing");
                let worktree = root.as_ref().and_then(|entry| entry.worktree.as_ref());
                let repo_path = workspace
                    .as_ref()
                    .map(|ws| ws.workspace_anchor.clone())
                    .or_else(|| notice.last_known_repo.clone());
                let branch = notice.last_known_branch.clone().or_else(|| {
                    worktree.and_then(|tree| {
                        tree.branch.clone().or_else(|| {
                            tree.branch_ref
                                .as_deref()
                                .and_then(short_branch_name)
                                .map(str::to_owned)
                        })
                    })
                });
                let branch_ref = worktree
                    .and_then(|tree| tree.branch_ref.clone())
                    .or_else(|| branch.as_ref().map(|b| format!("refs/heads/{b}")));
                let head_commit = notice.last_known_head_commit.clone().or_else(|| {
                    worktree.and_then(|tree| {
                        tree.head_commit
                            .clone()
                            .or_else(|| tree.resolved_base_commit.clone())
                    })
                });
                return Err(build_unavailable_execution_root_error(
                    UnavailableRootContext {
                        status,
                        reason,
                        detail: None,
                        execution_root_id: &notice.old_execution_root_id,
                        execution_root: &notice.old_execution_root,
                        workspace_id,
                        repo_path: repo_path.as_deref(),
                        repo_name: workspace.as_ref().and_then(|ws| ws.repo_name.as_deref()),
                        branch: branch.as_deref(),
                        branch_ref: branch_ref.as_deref(),
                        head_commit: head_commit.as_deref(),
                        detached: worktree.is_some_and(|tree| tree.detached),
                    },
                ));
            }
        }

        let mut admitted_guard: Option<crate::host_registry::CheckoutExecutionGuard> = None;

        // 2. Active GitWorktreeRoot must be live, unfenced, and identity-verified
        //    before executing commands or patches targeting it.
        let active_worktree_id = if let Some(active) = state
            .active_workspace_entry
            .as_ref()
            .filter(|entry| entry.projection_kind == WorkspaceProjectionKind::GitWorktreeRoot)
        {
            let targets_active = always_targets_active_root
                || requested_workdir.is_none()
                || requested_workdir.is_some_and(|value| !Path::new(value).is_absolute())
                || resolved_workdir.is_some_and(|dir| {
                    super::workspace::path_matches_checkout(dir, &active.execution_root)
                });
            if targets_active {
                let root = self
                    .inner
                    .runtime_db
                    .execution_root_entries()
                    .get(&active.execution_root_id)?;
                let workspace = self.workspace_entry_for_use(&active.workspace_id).await?;
                if let Some(bridge) = self.inner.host_bridge.as_ref() {
                    let mut fence_target =
                        crate::host_registry::CheckoutFenceTarget::from_root_id_and_path(
                            &active.execution_root_id,
                            &active.execution_root,
                        );
                    if let Some(dir) = resolved_workdir {
                        fence_target = fence_target.with_path(dir);
                    }
                    let observation = crate::runtime::workspace::WorkspaceExecutionObservation {
                        execution_id: format!(
                            "{execution_kind}:{}",
                            crate::ids::runtime_id("exec")
                        ),
                        holder_agent_id: state.id.clone(),
                        holder_incarnation: Some(self.instance_incarnation()),
                        workspace_id: Some(active.workspace_id.clone()),
                        execution_root_id: Some(active.execution_root_id.clone()),
                        root_generation: root
                            .as_ref()
                            .and_then(|r| r.worktree.as_ref())
                            .and_then(|w| w.generation.as_ref())
                            .map(|g| g.token.clone()),
                        execution_root_path: Some(active.execution_root.clone()),
                        intent: Some(intent),
                        state: crate::runtime::workspace::WorkspaceExecutionState::Running,
                    };
                    admitted_guard = Some(
                        bridge
                            .admit_checkout_execution(&fence_target, observation)
                            .map_err(|error| {
                                self.build_removal_in_progress_error(
                                    workspace.as_ref(),
                                    root.as_ref(),
                                    Some(active),
                                    &state,
                                    error.to_string(),
                                )
                            })?,
                    );
                }
                // Verify target_cwd as part of execution-root availability only
                // for the workspace's implicit cwd. Explicit command workdir
                // overrides are validated by the caller (e.g. `workdir_not_found`)
                // after the execution root itself is admitted.
                let target_cwd = requested_workdir
                    .is_none()
                    .then(|| resolved_workdir.unwrap_or(active.cwd.as_path()));
                self.verify_worktree_target_for_execution(
                    workspace.as_ref(),
                    root.as_ref(),
                    Some(active),
                    &state,
                    target_cwd,
                )
                .await?;
            }
            Some(active.execution_root_id.as_str())
        } else {
            if let Some(active) = state.active_workspace_entry.as_ref().filter(|entry| {
                entry.projection_kind == WorkspaceProjectionKind::CanonicalRoot
                    && entry.workspace_id != crate::types::agent_home_workspace_id(&state.id)
                    && entry.workspace_id != AGENT_HOME_WORKSPACE_ID
            }) {
                let targets_active = always_targets_active_root
                    || requested_workdir.is_none()
                    || requested_workdir.is_some_and(|value| !Path::new(value).is_absolute())
                    || resolved_workdir.is_some_and(|dir| {
                        super::workspace::path_matches_checkout(dir, &active.execution_root)
                    });
                if targets_active {
                    let workspace = self.workspace_entry_for_use(&active.workspace_id).await?;
                    let target_cwd = requested_workdir
                        .is_none()
                        .then(|| resolved_workdir.unwrap_or(active.cwd.as_path()));
                    self.verify_canonical_target_for_execution(
                        workspace.as_ref(),
                        &active.execution_root_id,
                        &active.execution_root,
                        target_cwd,
                    )?;
                }
            }
            None
        };

        // 3. Explicit workdir targeting another registered linked worktree
        //    (including via symlink alias) must also be fenced and verified.
        if let Some(dir) = resolved_workdir {
            let all_roots = self
                .inner
                .runtime_db
                .execution_root_entries()
                .latest_all()?;
            let mut matching = all_roots
                .into_iter()
                .filter(|entry| {
                    entry.root_kind == WorkspaceProjectionKind::GitWorktreeRoot
                        && (state
                            .attached_workspaces
                            .iter()
                            .any(|id| id == &entry.workspace_id)
                            || entry.worktree.as_ref().is_some_and(|tree| {
                                tree.registered_by_agent_id.as_ref() == Some(&state.id)
                                    && tree.registered_by_incarnation
                                        == Some(self.instance_incarnation())
                            }))
                        && super::workspace::path_matches_checkout(dir, &entry.filesystem_path)
                })
                .collect::<Vec<_>>();
            matching.sort_by(|left, right| {
                let left_len = normalize_absolute_path(&left.filesystem_path)
                    .components()
                    .count();
                let right_len = normalize_absolute_path(&right.filesystem_path)
                    .components()
                    .count();
                right_len
                    .cmp(&left_len)
                    .then_with(|| left.removed_at.is_some().cmp(&right.removed_at.is_some()))
                    .then_with(|| right.created_at.cmp(&left.created_at))
            });
            if let Some(entry) = matching.into_iter().next() {
                if active_worktree_id != Some(entry.execution_root_id.as_str()) {
                    let workspace = self.workspace_entry_for_use(&entry.workspace_id).await?;
                    if let Some(bridge) = self.inner.host_bridge.as_ref() {
                        let fence_target =
                            crate::host_registry::CheckoutFenceTarget::from_root_entry(&entry)
                                .with_path(dir);
                        let observation =
                            crate::runtime::workspace::WorkspaceExecutionObservation {
                                execution_id: format!(
                                    "{execution_kind}:{}",
                                    crate::ids::runtime_id("exec")
                                ),
                                holder_agent_id: state.id.clone(),
                                holder_incarnation: Some(self.instance_incarnation()),
                                workspace_id: Some(entry.workspace_id.clone()),
                                execution_root_id: Some(entry.execution_root_id.clone()),
                                root_generation: entry
                                    .worktree
                                    .as_ref()
                                    .and_then(|w| w.generation.as_ref())
                                    .map(|g| g.token.clone()),
                                execution_root_path: Some(entry.filesystem_path.clone()),
                                intent: Some(intent),
                                state: crate::runtime::workspace::WorkspaceExecutionState::Running,
                            };
                        admitted_guard = Some(
                            bridge
                                .admit_checkout_execution(&fence_target, observation)
                                .map_err(|error| {
                                    self.build_removal_in_progress_error(
                                        workspace.as_ref(),
                                        Some(&entry),
                                        None,
                                        &state,
                                        error.to_string(),
                                    )
                                })?,
                        );
                    }
                    let target_cwd = requested_workdir.is_none().then_some(dir);
                    self.verify_worktree_target_for_execution(
                        workspace.as_ref(),
                        Some(&entry),
                        None,
                        &state,
                        target_cwd,
                    )
                    .await?;
                }
            }
        }

        Ok(admitted_guard)
    }

    fn build_removal_in_progress_error(
        &self,
        workspace: Option<&WorkspaceEntry>,
        root: Option<&ExecutionRootEntry>,
        active: Option<&ActiveWorkspaceEntry>,
        state: &AgentState,
        detail: String,
    ) -> anyhow::Error {
        let execution_root_id = root
            .map(|entry| entry.execution_root_id.as_str())
            .or_else(|| active.map(|entry| entry.execution_root_id.as_str()))
            .unwrap_or("unknown");
        let execution_root = root
            .map(|entry| entry.filesystem_path.as_path())
            .or_else(|| active.map(|entry| entry.execution_root.as_path()))
            .unwrap_or_else(|| Path::new(""));
        let workspace_id = root
            .map(|entry| entry.workspace_id.as_str())
            .or_else(|| active.map(|entry| entry.workspace_id.as_str()));
        let worktree = root.and_then(|entry| entry.worktree.as_ref());
        let repo_path = workspace
            .map(|ws| ws.workspace_anchor.as_path())
            .or_else(|| active.map(|entry| entry.workspace_anchor.as_path()));
        let branch = active
            .and_then(|entry| super::workspace_recovery::last_known_branch_for(state, entry, root))
            .or_else(|| worktree.and_then(|tree| tree.branch.clone()));
        let branch_ref = worktree
            .and_then(|tree| tree.branch_ref.clone())
            .or_else(|| branch.as_ref().map(|b| format!("refs/heads/{b}")));
        let head_commit = super::workspace_recovery::last_known_head_commit_for(root);
        build_unavailable_execution_root_error(UnavailableRootContext {
            status: "unavailable",
            reason: "removal_in_progress",
            detail: Some(detail),
            execution_root_id,
            execution_root,
            workspace_id,
            repo_path,
            repo_name: workspace.and_then(|ws| ws.repo_name.as_deref()),
            branch: branch.as_deref(),
            branch_ref: branch_ref.as_deref(),
            head_commit: head_commit.as_deref(),
            detached: worktree.is_some_and(|tree| tree.detached),
        })
    }

    fn verify_canonical_target_for_execution(
        &self,
        workspace: Option<&WorkspaceEntry>,
        execution_root_id: &str,
        execution_root: &Path,
        target_cwd: Option<&Path>,
    ) -> Result<()> {
        let workspace_id = workspace.map(|ws| ws.workspace_id.as_str());
        let repo_path = workspace
            .map(|ws| ws.workspace_anchor.as_path())
            .or(Some(execution_root));
        let repo_name = workspace.and_then(|ws| ws.repo_name.as_deref());
        let fail = |reason: &'static str, detail: Option<String>| {
            Err(build_unavailable_execution_root_error(
                UnavailableRootContext {
                    status: "unavailable",
                    reason,
                    detail,
                    execution_root_id,
                    execution_root,
                    workspace_id,
                    repo_path,
                    repo_name,
                    branch: None,
                    branch_ref: None,
                    head_commit: None,
                    detached: false,
                },
            ))
        };
        match super::worktree_evidence::ordinary_directory_classified(execution_root) {
            Ok(Some(_)) => {}
            Ok(None) => return fail("directory_missing", None),
            Err(super::worktree_evidence::PathProbeError::PermissionDenied(detail)) => {
                return fail("permission_denied", Some(detail));
            }
            Err(super::worktree_evidence::PathProbeError::NotDirectory(detail)) => {
                return fail("path_not_directory", Some(detail));
            }
            Err(super::worktree_evidence::PathProbeError::Io(detail)) => {
                return fail("mount_or_repository_uncertain", Some(detail));
            }
        }
        if let Err(error) = std::fs::read_dir(execution_root) {
            let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "mount_or_repository_uncertain"
            };
            return fail(
                reason,
                Some(format!(
                    "directory is not readable: {} ({error})",
                    execution_root.display()
                )),
            );
        }
        if let Some(dir) = target_cwd {
            if path_targets_root(dir, execution_root) {
                match super::worktree_evidence::ordinary_directory_classified(dir) {
                    Ok(Some(_)) => {
                        if let Err(error) = std::fs::read_dir(dir) {
                            let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                                "cwd_permission_denied"
                            } else {
                                "cwd_unavailable"
                            };
                            return fail(
                                reason,
                                Some(format!(
                                    "directory is not readable: {} ({error})",
                                    dir.display()
                                )),
                            );
                        }
                    }
                    Ok(None) => {
                        return fail(
                            "cwd_unavailable",
                            Some(format!("directory does not exist: {}", dir.display())),
                        );
                    }
                    Err(super::worktree_evidence::PathProbeError::PermissionDenied(detail)) => {
                        return fail("cwd_permission_denied", Some(detail));
                    }
                    Err(super::worktree_evidence::PathProbeError::NotDirectory(detail)) => {
                        return fail("path_not_directory", Some(detail));
                    }
                    Err(super::worktree_evidence::PathProbeError::Io(detail)) => {
                        return fail("cwd_unavailable", Some(detail));
                    }
                }
            }
        }
        Ok(())
    }

    async fn verify_worktree_target_for_execution(
        &self,
        workspace: Option<&WorkspaceEntry>,
        root: Option<&ExecutionRootEntry>,
        active: Option<&ActiveWorkspaceEntry>,
        state: &AgentState,
        target_cwd: Option<&Path>,
    ) -> Result<()> {
        let execution_root_id = root
            .map(|entry| entry.execution_root_id.as_str())
            .or_else(|| active.map(|entry| entry.execution_root_id.as_str()))
            .unwrap_or("unknown");
        let execution_root = root
            .map(|entry| entry.filesystem_path.as_path())
            .or_else(|| active.map(|entry| entry.execution_root.as_path()))
            .ok_or_else(|| anyhow!("missing worktree path"))?;
        let workspace_id = root
            .map(|entry| entry.workspace_id.as_str())
            .or_else(|| active.map(|entry| entry.workspace_id.as_str()));
        let worktree = root.and_then(|entry| entry.worktree.as_ref());
        let repo_path = workspace
            .map(|ws| ws.workspace_anchor.as_path())
            .or_else(|| active.map(|entry| entry.workspace_anchor.as_path()));
        let repo_name = workspace.and_then(|ws| ws.repo_name.as_deref());
        let branch = active
            .and_then(|entry| super::workspace_recovery::last_known_branch_for(state, entry, root))
            .or_else(|| {
                worktree.and_then(|tree| {
                    tree.branch.clone().or_else(|| {
                        tree.branch_ref
                            .as_deref()
                            .and_then(short_branch_name)
                            .map(str::to_owned)
                    })
                })
            });
        let branch_ref = worktree
            .and_then(|tree| tree.branch_ref.clone())
            .or_else(|| branch.as_ref().map(|b| format!("refs/heads/{b}")));
        let head_commit = super::workspace_recovery::last_known_head_commit_for(root);
        let detached = worktree.is_some_and(|tree| tree.detached);

        let fail = |status: &'static str, reason: &'static str, detail: Option<String>| {
            Err(build_unavailable_execution_root_error(
                UnavailableRootContext {
                    status,
                    reason,
                    detail,
                    execution_root_id,
                    execution_root,
                    workspace_id,
                    repo_path,
                    repo_name,
                    branch: branch.as_deref(),
                    branch_ref: branch_ref.as_deref(),
                    head_commit: head_commit.as_deref(),
                    detached,
                },
            ))
        };

        if root.is_some_and(|entry| entry.removed_at.is_some()) {
            let dir_present = matches!(
                super::worktree_evidence::ordinary_directory(execution_root),
                Ok(Some(_))
            );
            if dir_present {
                return fail("unavailable", "root_present_but_registered_removed", None);
            }
            return fail("removed", "root_removed", None);
        }
        if root.is_some_and(|entry| {
            entry.worktree.as_ref().is_some_and(|tree| {
                tree.removal_intent.is_some()
                    || super::worktree_evidence::has_legacy_removal_intent(tree)
            })
        }) {
            return fail(
                "unavailable",
                "removal_pending",
                Some("worktree has an unsettled removal intent; revalidate before use".into()),
            );
        }

        if let (Some(ws), Some(entry)) = (workspace, root) {
            if super::worktree_evidence::has_registered_repository_identity(entry) {
                let ws_clone = ws.clone();
                let entry_clone = entry.clone();
                let probe = tokio::task::spawn_blocking(move || {
                    super::worktree_evidence::probe_worktree(&ws_clone, &entry_clone)
                })
                .await
                .map_err(|error| anyhow!("worktree verification worker failed: {error}"))?;
                match probe {
                    super::worktree_evidence::WorktreeProbe::Verified => {}
                    super::worktree_evidence::WorktreeProbe::DoubleAbsent => {
                        return fail("unavailable", "directory_missing", None);
                    }
                    super::worktree_evidence::WorktreeProbe::PathAbsentGitListed { detail } => {
                        return fail(
                            "unavailable",
                            "directory_missing_lingering_git_record",
                            Some(detail),
                        );
                    }
                    super::worktree_evidence::WorktreeProbe::Moved { detail, .. } => {
                        return fail("unavailable", "worktree_moved", Some(detail));
                    }
                    super::worktree_evidence::WorktreeProbe::ReplacedOrMismatched {
                        detail,
                        ..
                    } => {
                        return fail("unavailable", "identity_mismatch", Some(detail));
                    }
                    super::worktree_evidence::WorktreeProbe::NotDirectory { detail } => {
                        return fail("unavailable", "path_not_directory", Some(detail));
                    }
                    super::worktree_evidence::WorktreeProbe::PermissionDenied { detail } => {
                        return fail("unavailable", "permission_denied", Some(detail));
                    }
                    super::worktree_evidence::WorktreeProbe::MountOrRepositoryUncertain {
                        detail,
                    } => {
                        return fail("unavailable", "mount_or_repository_uncertain", Some(detail));
                    }
                    super::worktree_evidence::WorktreeProbe::GitProbeFailed { detail } => {
                        return fail("unavailable", "git_probe_failed", Some(detail));
                    }
                    super::worktree_evidence::WorktreeProbe::PendingOperation { detail } => {
                        return fail("unavailable", "removal_pending", Some(detail));
                    }
                    super::worktree_evidence::WorktreeProbe::RepositoryIdentityUnproven => {
                        return fail(
                            "unavailable",
                            "identity_mismatch",
                            Some(super::worktree_evidence::REPOSITORY_IDENTITY_UNPROVEN.into()),
                        );
                    }
                }
            } else {
                match super::worktree_evidence::ordinary_directory_classified(execution_root) {
                    Err(super::worktree_evidence::PathProbeError::PermissionDenied(detail)) => {
                        return fail("unavailable", "permission_denied", Some(detail));
                    }
                    Err(super::worktree_evidence::PathProbeError::NotDirectory(detail)) => {
                        return fail("unavailable", "path_not_directory", Some(detail));
                    }
                    Err(super::worktree_evidence::PathProbeError::Io(detail)) => {
                        return fail("unavailable", "mount_or_repository_uncertain", Some(detail));
                    }
                    Ok(None) => {
                        let ws_clone = ws.clone();
                        let entry_clone = entry.clone();
                        let listed = tokio::task::spawn_blocking(move || {
                            super::worktree_evidence::inventory_lists_registered_root(
                                &ws_clone,
                                &entry_clone,
                            )
                        })
                        .await
                        .map_err(|error| anyhow!("worktree verification worker failed: {error}"))?;
                        match listed {
                            Ok(true) => {
                                return fail(
                                    "unavailable",
                                    "directory_missing_lingering_git_record",
                                    None,
                                );
                            }
                            Ok(false) => {
                                return fail("unavailable", "directory_missing", None);
                            }
                            Err(error) => {
                                return match super::worktree_evidence::classify_evidence_error(
                                    &error,
                                ) {
                                    super::worktree_evidence::WorktreeProbe::PermissionDenied {
                                        detail,
                                    } => fail("unavailable", "permission_denied", Some(detail)),
                                    super::worktree_evidence::WorktreeProbe::MountOrRepositoryUncertain {
                                        detail,
                                    } => fail(
                                        "unavailable",
                                        "mount_or_repository_uncertain",
                                        Some(detail),
                                    ),
                                    _ => fail(
                                        "unavailable",
                                        "git_probe_failed",
                                        Some(format!("{error:#}")),
                                    ),
                                };
                            }
                        }
                    }
                    Ok(Some(_)) => {}
                }
                if entry
                    .worktree
                    .as_ref()
                    .and_then(|tree| tree.git_common_dir.as_ref())
                    .is_some()
                    && !std::fs::symlink_metadata(execution_root.join(".git"))
                        .map(|metadata| metadata.is_file())
                        .unwrap_or(false)
                {
                    return fail(
                        "unavailable",
                        "identity_mismatch",
                        Some("linked worktree .git metadata link is missing or replaced".into()),
                    );
                }
            }
        } else {
            match super::worktree_evidence::ordinary_directory_classified(execution_root) {
                Err(super::worktree_evidence::PathProbeError::PermissionDenied(detail)) => {
                    return fail("unavailable", "permission_denied", Some(detail));
                }
                Err(super::worktree_evidence::PathProbeError::NotDirectory(detail)) => {
                    return fail("unavailable", "path_not_directory", Some(detail));
                }
                Err(super::worktree_evidence::PathProbeError::Io(detail)) => {
                    return fail("unavailable", "mount_or_repository_uncertain", Some(detail));
                }
                Ok(None) => return fail("unavailable", "directory_missing", None),
                Ok(Some(_)) => {}
            }
        }

        if let Err(error) = std::fs::read_dir(execution_root) {
            let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "mount_or_repository_uncertain"
            };
            return fail(
                "unavailable",
                reason,
                Some(format!(
                    "directory is not readable: {} ({error})",
                    execution_root.display()
                )),
            );
        }

        if let Some(dir) = target_cwd {
            if path_targets_root(dir, execution_root) {
                if let Err(error) = std::fs::read_dir(dir) {
                    let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                        "cwd_permission_denied"
                    } else {
                        "cwd_unavailable"
                    };
                    return fail(
                        "unavailable",
                        reason,
                        Some(format!(
                            "directory is not readable: {} ({error})",
                            dir.display()
                        )),
                    );
                }
            }
        }

        Ok(())
    }

    pub(crate) async fn workspace_state_result(&self) -> Result<WorkspaceStateResult> {
        self.workspace_state_result_with_options(WorkspaceStateOptions::default())
            .await
    }

    pub(crate) async fn workspace_state_result_with_options(
        &self,
        options: WorkspaceStateOptions,
    ) -> Result<WorkspaceStateResult> {
        enum FsIdentityProbe {
            CachedInventoryMismatch,
            Moved(PathBuf),
            MissingWithAdminDir,
            MissingNeedsMarkerScan,
            VerifiedPresent,
        }

        fn probe_worktree_fs_and_identity_blocking(
            workspace: &WorkspaceEntry,
            entry: &ExecutionRootEntry,
            has_listed_record: bool,
            inventory_from_cache: bool,
        ) -> Result<FsIdentityProbe> {
            let dir_present = match super::worktree_evidence::ordinary_directory_classified(
                &entry.filesystem_path,
            ) {
                Ok(meta) => meta.is_some(),
                Err(super::worktree_evidence::PathProbeError::PermissionDenied(detail)) => {
                    anyhow::bail!("permission_denied: {detail}");
                }
                Err(super::worktree_evidence::PathProbeError::NotDirectory(detail)) => {
                    anyhow::bail!("path_not_directory: {detail}");
                }
                Err(super::worktree_evidence::PathProbeError::Io(detail)) => {
                    anyhow::bail!("mount_or_repository_uncertain: {detail}");
                }
            };
            if inventory_from_cache && dir_present != has_listed_record {
                return Ok(FsIdentityProbe::CachedInventoryMismatch);
            }
            if !dir_present {
                if let Some(admin) = entry
                    .worktree
                    .as_ref()
                    .and_then(|tree| tree.git_dir.as_deref())
                {
                    if matches!(
                        super::worktree_evidence::ordinary_directory_classified(admin),
                        Ok(Some(_))
                    ) {
                        if let Ok(Some(target)) =
                            super::worktree_evidence::read_admin_gitdir_checkout(admin)
                        {
                            if target != entry.filesystem_path {
                                return Ok(FsIdentityProbe::Moved(target));
                            }
                        }
                        return Ok(FsIdentityProbe::MissingWithAdminDir);
                    }
                }
                return Ok(FsIdentityProbe::MissingNeedsMarkerScan);
            }
            if !has_listed_record {
                anyhow::bail!(
                    "worktree is missing from live git state; path is occupied by an unregistered directory"
                );
            }
            if matches!(
                std::fs::symlink_metadata(entry.filesystem_path.join(".git")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            ) {
                anyhow::bail!("worktree path is not a git repository (missing .git metadata)");
            }
            super::worktree_evidence::with_git_budget(DISPLAY_GIT_COMMAND_TIMEOUT, || {
                super::worktree_evidence::verify_live_generation_without_inventory(workspace, entry)
            })
            .map_err(
                |error| match super::worktree_evidence::classify_evidence_error(&error) {
                    super::worktree_evidence::WorktreeProbe::PermissionDenied { detail } => {
                        anyhow!("permission_denied: {detail}")
                    }
                    super::worktree_evidence::WorktreeProbe::MountOrRepositoryUncertain {
                        detail,
                    } => {
                        anyhow!("mount_or_repository_uncertain: {detail}")
                    }
                    _ => anyhow!("worktree identity mismatch: {error}"),
                },
            )?;
            Ok(FsIdentityProbe::VerifiedPresent)
        }

        let _total = attribution::WORKSPACE_STATE_TOTAL.start();
        let state = {
            let lock_wait = attribution::WORKSPACE_STATE_AGENT_LOCK.start();
            let guard = self.inner.agent.lock().await;
            drop(lock_wait);
            let _clone = attribution::WORKSPACE_STATE_AGENT_CLONE.start();
            guard.state.clone()
        };
        let active_projection = state.active_workspace_entry.as_ref().map(|entry| {
            (
                entry.workspace_id.as_str(),
                entry.execution_root_id.as_str(),
            )
        });
        let (workspaces, mut execution_roots) =
            self.inner.runtime_db.load_workspace_state_records(
                &state.id,
                self.instance_incarnation(),
                &state.attached_workspaces,
                active_projection,
                options.include_removed,
            )?;

        let workspaces_by_id: HashMap<String, WorkspaceEntry> = workspaces
            .iter()
            .cloned()
            .map(|ws| (ws.workspace_id.clone(), ws))
            .collect();
        let cache = self.workspace_state_git_cache();

        let mut inspect_indices = Vec::new();
        for (idx, entry) in execution_roots.iter_mut().enumerate() {
            if entry.root_kind != WorkspaceProjectionKind::GitWorktreeRoot {
                continue;
            }
            if entry.removed_at.is_some() {
                if let Some(worktree) = entry.worktree.as_mut() {
                    worktree.availability = Some(WorktreeAvailability::Removed);
                }
                continue;
            }
            let repository_identity_proven =
                super::worktree_evidence::has_registered_repository_identity(entry);
            let worktree = entry
                .worktree
                .get_or_insert_with(|| WorktreeArtifactMetadata {
                    provenance: WorktreeProvenance::Discovered,
                    registered_by_agent_id: Some(state.id.clone()),
                    registered_by_incarnation: Some(self.instance_incarnation()),
                    authorized_agent_ids: vec![state.id.clone()],
                    branch: None,
                    branch_ref: None,
                    head_commit: None,
                    detached: false,
                    requested_base_ref: None,
                    resolved_base_commit: None,
                    git_common_dir: None,
                    git_dir: None,
                    generation: None,
                    removal_intent: None,
                    last_cleanup: None,
                    availability: None,
                });
            if !repository_identity_proven {
                worktree.availability = Some(WorktreeAvailability::Unavailable);
                worktree.last_cleanup = Some(WorktreeCleanupEvidence {
                    status: "repository_identity_unproven".into(),
                    changed_files: Vec::new(),
                    error: Some(super::worktree_evidence::REPOSITORY_IDENTITY_UNPROVEN.into()),
                    inspected_at: chrono::Utc::now(),
                });
                continue;
            }
            if !workspaces_by_id.contains_key(&entry.workspace_id) {
                worktree.availability = Some(WorktreeAvailability::Unavailable);
                continue;
            }
            inspect_indices.push(idx);
        }

        if !inspect_indices.is_empty() {
            if options.refresh {
                let mut refreshed_common_dirs = HashSet::new();
                for &idx in &inspect_indices {
                    if let Some(common_dir) = execution_roots[idx]
                        .worktree
                        .as_ref()
                        .and_then(|tree| tree.git_common_dir.as_ref())
                    {
                        if refreshed_common_dirs.insert(common_dir.clone()) {
                            cache.invalidate_common_dir(common_dir);
                        }
                    }
                }
            }

            let mut distinct_workspaces = Vec::new();
            let mut seen_workspaces = HashSet::new();
            for &idx in &inspect_indices {
                let ws_id = &execution_roots[idx].workspace_id;
                if seen_workspaces.insert(ws_id.clone()) {
                    if let Some(ws) = workspaces_by_id.get(ws_id) {
                        distinct_workspaces.push(ws.clone());
                    }
                }
            }

            let inventory_pairs = stream::iter(distinct_workspaces)
                .map(|ws| {
                    let ws_id = ws.workspace_id.clone();
                    let key = WorkspaceInventoryKey {
                        workspace_id: ws.workspace_id.clone(),
                        workspace_anchor: ws.workspace_anchor.clone(),
                    };
                    async move {
                        let loaded = cache
                            .get_or_load_inventory(key, options.refresh, || {
                                let ws_for_load = ws.clone();
                                async move {
                                    let _permit = cache.acquire_inspection_permit().await;
                                    let mut timer = attribution::WORKSPACE_STATE_GIT_LIST.start();
                                    let records = self
                                        .display_git_worktree_records(&ws_for_load)
                                        .await
                                        .map_err(|err| err.to_string())?;
                                    timer.rows(records.len());
                                    let map = records
                                        .into_iter()
                                        .map(|record| (record.path.clone(), record))
                                        .collect();
                                    Ok(Arc::new(map))
                                }
                            })
                            .await;
                        (ws_id, loaded)
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_WORKTREE_INSPECTIONS)
                .collect::<Vec<_>>()
                .await;
            let inventories: HashMap<
                String,
                std::result::Result<(Arc<HashMap<PathBuf, GitWorktreeRecord>>, bool), String>,
            > = inventory_pairs.into_iter().collect();

            let root_tasks = inspect_indices
                .into_iter()
                .map(|idx| {
                    let entry_snapshot = execution_roots[idx].clone();
                    let workspace_snapshot = workspaces_by_id
                        .get(&entry_snapshot.workspace_id)
                        .cloned()
                        .expect("workspace verified above");
                    let ws_inventory = inventories
                        .get(&entry_snapshot.workspace_id)
                        .cloned()
                        .expect("workspace inventory loaded above");
                    async move {
                        let inspection = async {
                            let (mut records, mut from_cache) =
                                ws_inventory.map_err(|error| anyhow!("{error}"))?;
                            let probe = loop {
                                let has_listed =
                                    records.contains_key(&entry_snapshot.filesystem_path);
                                let ws_for_probe = workspace_snapshot.clone();
                                let entry_for_probe = entry_snapshot.clone();
                                let outcome = {
                                    let _permit = cache.acquire_inspection_permit().await;
                                    tokio::task::spawn_blocking(move || {
                                        probe_worktree_fs_and_identity_blocking(
                                            &ws_for_probe,
                                            &entry_for_probe,
                                            has_listed,
                                            from_cache,
                                        )
                                    })
                                    .await
                                    .map_err(|error| {
                                        anyhow!("worktree identity check failed: {error}")
                                    })??
                                };
                                match outcome {
                                    FsIdentityProbe::CachedInventoryMismatch => {
                                        let key = WorkspaceInventoryKey {
                                            workspace_id: workspace_snapshot.workspace_id.clone(),
                                            workspace_anchor: workspace_snapshot
                                                .workspace_anchor
                                                .clone(),
                                        };
                                        let (fresh_records, _) = cache
                                            .get_or_load_inventory(key, true, || {
                                                let ws_for_load = workspace_snapshot.clone();
                                                async move {
                                                    let _permit =
                                                        cache.acquire_inspection_permit().await;
                                                    let mut timer =
                                                        attribution::WORKSPACE_STATE_GIT_LIST
                                                            .start();
                                                    let list = self
                                                        .display_git_worktree_records(&ws_for_load)
                                                        .await
                                                        .map_err(|err| err.to_string())?;
                                                    timer.rows(list.len());
                                                    Ok(Arc::new(
                                                        list.into_iter()
                                                            .map(|r| (r.path.clone(), r))
                                                            .collect(),
                                                    ))
                                                }
                                            })
                                            .await
                                            .map_err(|error| anyhow!("{error}"))?;
                                        records = fresh_records;
                                        from_cache = false;
                                    }
                                    other => break other,
                                }
                            };

                            match probe {
                                FsIdentityProbe::CachedInventoryMismatch => {
                                    unreachable!("handled in loop")
                                }
                                FsIdentityProbe::Moved(moved_to) => {
                                    anyhow::bail!(
                                        "worktree_moved: worktree directory moved to {}",
                                        moved_to.display()
                                    );
                                }
                                FsIdentityProbe::MissingWithAdminDir => {
                                    anyhow::bail!(
                                        "worktree directory is missing while Git worktree record still exists"
                                    );
                                }
                                FsIdentityProbe::MissingNeedsMarkerScan => {
                                    if let Some(worktree) = entry_snapshot.worktree.as_ref() {
                                        if let (Some(common), Some(generation)) = (
                                            worktree.git_common_dir.as_ref(),
                                            worktree.generation.as_ref(),
                                        ) {
                                            let common_path = common.clone();
                                            let (markers, _) = cache
                                                .get_or_load_common_dir_markers(
                                                    common_path.clone(),
                                                    false,
                                                    || {
                                                        let scan_dir = common_path.clone();
                                                        async move {
                                                            let _permit = cache
                                                                .acquire_inspection_permit()
                                                                .await;
                                                            tokio::task::spawn_blocking(move || {
                                                                Arc::new(
                                                                    super::worktree_evidence::scan_worktree_markers(
                                                                        &scan_dir,
                                                                    ),
                                                                )
                                                            })
                                                            .await
                                                            .map_err(|err| err.to_string())
                                                        }
                                                    },
                                                )
                                                .await
                                                .map_err(|err| anyhow!("{err}"))?;
                                            if let Some((_, Some(moved_to))) =
                                                markers.get(&generation.token)
                                            {
                                                if moved_to.as_path()
                                                    != entry_snapshot.filesystem_path.as_path()
                                                {
                                                    anyhow::bail!(
                                                        "worktree_moved: worktree directory moved to {}",
                                                        moved_to.display()
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    if records.contains_key(&entry_snapshot.filesystem_path) {
                                        anyhow::bail!(
                                            "worktree directory is missing while Git worktree record still exists"
                                        );
                                    }
                                    anyhow::bail!("worktree is missing from live git state");
                                }
                                FsIdentityProbe::VerifiedPresent => {}
                            }

                            let record = records
                                .get(&entry_snapshot.filesystem_path)
                                .cloned()
                                .ok_or_else(|| {
                                    anyhow!(
                                        "worktree is missing from live git state; path is occupied by an unregistered directory"
                                    )
                                })?;

                            let maybe_status = if options.include_git_status {
                                let generation_token = entry_snapshot
                                    .worktree
                                    .as_ref()
                                    .and_then(|tree| tree.generation.as_ref())
                                    .map(|gen| gen.token.clone());
                                let status = match generation_token {
                                    Some(token) => {
                                        let key = WorktreeStatusKey {
                                            workspace_id: workspace_snapshot.workspace_id.clone(),
                                            execution_root_id: entry_snapshot
                                                .execution_root_id
                                                .clone(),
                                            filesystem_path: record.path.clone(),
                                            generation_token: token,
                                            head_commit: record.head.clone(),
                                            branch_ref: record.branch_ref.clone(),
                                            detached: record.detached,
                                            locked: record.locked.clone(),
                                        };
                                        let ws_for_status = workspace_snapshot.clone();
                                        let path_for_status = record.path.clone();
                                        let (cached_status, _) = cache
                                            .get_or_load_worktree_status(
                                                key,
                                                options.refresh,
                                                || {
                                                    let ws_s = ws_for_status.clone();
                                                    let path_s = path_for_status.clone();
                                                    async move {
                                                        let _permit = cache
                                                            .acquire_inspection_permit()
                                                            .await;
                                                        let mut timer = attribution::WORKSPACE_STATE_GIT_STATUS.start();
                                                        let changed_files = self
                                                            .display_changed_files(&ws_s, &path_s)
                                                            .await
                                                            .map_err(|err| err.to_string())?;
                                                        timer.rows(changed_files.len());
                                                        Ok(CachedWorktreeStatus {
                                                            changed_files,
                                                            inspected_at: chrono::Utc::now(),
                                                        })
                                                    }
                                                },
                                            )
                                            .await
                                            .map_err(|err| anyhow!("{err}"))?;
                                        cached_status
                                    }
                                    None => {
                                        let _permit = cache.acquire_inspection_permit().await;
                                        let mut timer =
                                            attribution::WORKSPACE_STATE_GIT_STATUS.start();
                                        let changed_files = self
                                            .display_changed_files(
                                                &workspace_snapshot,
                                                &record.path,
                                            )
                                            .await?;
                                        timer.rows(changed_files.len());
                                        CachedWorktreeStatus {
                                            changed_files,
                                            inspected_at: chrono::Utc::now(),
                                        }
                                    }
                                };
                                Some(status)
                            } else {
                                None
                            };

                            Ok::<_, anyhow::Error>((record, maybe_status))
                        }
                        .await;
                        (idx, inspection)
                    }
                })
                .collect::<Vec<_>>();

            let root_outcomes = stream::iter(root_tasks)
                .buffer_unordered(MAX_CONCURRENT_WORKTREE_INSPECTIONS)
                .collect::<Vec<_>>()
                .await;

            for (idx, inspection) in root_outcomes {
                let worktree = execution_roots[idx]
                    .worktree
                    .as_mut()
                    .expect("worktree metadata inserted above");
                match inspection {
                    Ok((record, maybe_status)) => {
                        worktree.availability = Some(WorktreeAvailability::Available);
                        worktree.branch = record
                            .branch_ref
                            .as_deref()
                            .and_then(short_branch_name)
                            .map(str::to_owned);
                        worktree.branch_ref = record.branch_ref;
                        worktree.head_commit = record.head;
                        worktree.detached = record.detached;
                        if let Some(status) = maybe_status {
                            worktree.last_cleanup = Some(WorktreeCleanupEvidence {
                                status: if status.changed_files.is_empty() {
                                    "clean".into()
                                } else {
                                    "dirty".into()
                                },
                                changed_files: status.changed_files,
                                error: record
                                    .locked
                                    .filter(|reason| !reason.is_empty())
                                    .map(|reason| format!("worktree is locked: {reason}")),
                                inspected_at: status.inspected_at,
                            });
                        }
                    }
                    Err(error) => {
                        worktree.availability = Some(WorktreeAvailability::Unavailable);
                        worktree.last_cleanup = Some(WorktreeCleanupEvidence {
                            status: "inspection_failed".into(),
                            changed_files: Vec::new(),
                            error: Some(error.to_string()),
                            inspected_at: chrono::Utc::now(),
                        });
                    }
                }
            }
        }
        execution_roots.sort_by(|left, right| {
            left.workspace_id
                .cmp(&right.workspace_id)
                .then_with(|| left.execution_root_id.cmp(&right.execution_root_id))
        });

        let usage = {
            let mut timer = attribution::WORKSPACE_STATE_OCCUPANCIES.start();
            let live_executions = self.current_live_executions()?;
            let policy = super::workspace::WorkspaceUsageDisplayPolicy::for_agent(
                &state.id,
                state.attached_workspaces.iter().cloned(),
            );
            let mut queried_roots = Vec::<(String, String)>::new();
            let mut seen_roots = HashSet::<(String, String)>::new();
            if let Some(active) = state.active_workspace_entry.as_ref() {
                let active_is_removed_tombstone = execution_roots.iter().any(|entry| {
                    entry.removed_at.is_some()
                        && entry.workspace_id == active.workspace_id
                        && entry.execution_root_id == active.execution_root_id
                });
                if !active_is_removed_tombstone {
                    let key = (
                        active.workspace_id.clone(),
                        active.execution_root_id.clone(),
                    );
                    if seen_roots.insert(key.clone()) {
                        queried_roots.push(key);
                    }
                }
            }
            for entry in &execution_roots {
                if entry.removed_at.is_some() {
                    continue;
                }
                let key = (entry.workspace_id.clone(), entry.execution_root_id.clone());
                if seen_roots.insert(key.clone()) {
                    queried_roots.push(key);
                }
            }
            let queries: Vec<super::workspace::WorkspaceUsageQuery> = queried_roots
                .into_iter()
                .map(|(workspace_id, execution_root_id)| {
                    super::workspace::WorkspaceUsageQuery::for_workspace(workspace_id)
                        .with_execution_root(execution_root_id)
                })
                .collect();
            let raw_views = super::workspace::query_workspace_display_usage_batch(
                &self.inner.runtime_db,
                &queries,
                &live_executions,
            )?;
            let mut usage_views = Vec::<WorkspaceRootUsageView>::with_capacity(raw_views.len());
            for view in raw_views {
                let display = view.project_for_display(&policy);
                usage_views.push(super::workspace::display_usage_to_wire(display));
            }
            usage_views.sort_by(|left, right| {
                left.workspace_id
                    .cmp(&right.workspace_id)
                    .then_with(|| left.execution_root_id.cmp(&right.execution_root_id))
            });
            timer.rows(usage_views.len());
            usage_views
        };

        let active_effective_access =
            super::workspace::resolve_effective_workspace_access(&state, None);
        let active = state.active_workspace_entry.as_ref().map(|entry| {
            WorkspaceActiveProjection::from_active_entry(entry, active_effective_access)
        });

        Ok(WorkspaceStateResult {
            agent_id: state.id,
            attached_workspace_ids: state.attached_workspaces,
            workspaces,
            active,
            execution_roots,
            usage,
            workspace_capabilities: Some(WorkspaceCapabilities::current()),
            occupancies: Vec::new(),
            summary_text: Some(
                "workspace bindings, active projection, worktree artifacts, and non-exclusive usage (concurrent writers can interfere; use separate worktrees when isolation matters)"
                    .into(),
            ),
        })
    }

    pub(crate) async fn attach_workspace_path(
        &self,
        path: PathBuf,
    ) -> Result<AttachWorkspaceResult> {
        let _admission = self.execution_admission_lease()?;
        let discovery = crate::system::workspace::discover_workspace_path(&path)?;
        let workspace = self
            .ensure_workspace_entry_for_path(discovery.workspace_anchor.clone())
            .await?;
        let state = self.agent_state().await?;
        let already_attached = state
            .attached_workspaces
            .iter()
            .any(|workspace_id| workspace_id == &workspace.workspace_id);
        if !already_attached {
            self.attach_workspace(&workspace).await?;
        }
        Ok(AttachWorkspaceResult {
            workspace,
            already_attached,
            active_unchanged: true,
            discovered_projection_kind: discovery.projection_kind,
            discovered_execution_root: Some(discovery.execution_root),
            summary_text: Some(if already_attached {
                "workspace was already attached; active projection was unchanged".into()
            } else {
                "workspace attached; active projection was unchanged".into()
            }),
        })
    }

    pub(crate) async fn detach_workspace_with_fallback(
        &self,
        workspace_id: &str,
    ) -> Result<DetachWorkspaceResult> {
        let _admission = self.execution_admission_lease()?;
        let state = self.agent_state().await?;
        let canonical_agent_home_id = crate::types::agent_home_workspace_id(&state.id);
        if workspace_id == AGENT_HOME_WORKSPACE_ID || workspace_id == canonical_agent_home_id {
            return Err(RuntimeError::validation(
                "agent_home_not_detachable",
                "AgentHome cannot be detached",
            )
            .into());
        }
        let switched_to_agent_home = state
            .active_workspace_entry
            .as_ref()
            .is_some_and(|entry| entry.workspace_id == workspace_id);
        let retained_execution_roots = self
            .inner
            .runtime_db
            .execution_root_entries()
            .active_for_workspace(workspace_id)?
            .into_iter()
            .filter(|entry| entry.root_kind == WorkspaceProjectionKind::GitWorktreeRoot)
            .collect::<Vec<_>>();
        self.detach_workspace(workspace_id).await?;
        Ok(DetachWorkspaceResult {
            workspace_id: workspace_id.to_string(),
            detached: true,
            switched_to_agent_home,
            retained_execution_roots,
            summary_text: Some(if switched_to_agent_home {
                "switched to agent_home and detached workspace; worktree artifacts were retained"
                    .into()
            } else {
                "workspace detached; worktree artifacts were retained".into()
            }),
        })
    }

    async fn resolve_attached_workspace_path(
        &self,
        path: &Path,
        state: &AgentState,
    ) -> Result<(
        WorkspaceEntry,
        crate::system::workspace::WorkspacePathDiscovery,
    )> {
        let discovery = crate::system::workspace::discover_workspace_path(path)?;
        let workspace = self
            .inner
            .storage
            .latest_workspace_entries()?
            .into_iter()
            .find(|entry| {
                entry.workspace_anchor == discovery.workspace_anchor
                    && state
                        .attached_workspaces
                        .iter()
                        .any(|attached| attached == &entry.workspace_id)
            })
            .ok_or_else(|| {
                RuntimeError::conflict(
                    "workspace_not_attached",
                    format!(
                        "workspace for `{}` is not attached; attach canonical root `{}` first",
                        path.display(),
                        discovery.workspace_anchor.display()
                    ),
                )
            })?;
        Ok((workspace, discovery))
    }

    async fn resolve_registered_execution_root_path(
        &self,
        path: &Path,
        state: &AgentState,
    ) -> Result<ExecutionRootEntry> {
        let (workspace, discovery) = self.resolve_attached_workspace_path(path, state).await?;
        let candidates = self
            .inner
            .runtime_db
            .execution_root_entries()
            .active_for_workspace(&workspace.workspace_id)?
            .into_iter()
            .filter(|entry| {
                entry.root_kind == discovery.projection_kind
                    && entry.filesystem_path == discovery.execution_root
            })
            .collect::<Vec<_>>();
        match candidates.as_slice() {
            [entry] => Ok(entry.clone()),
            [] => Err(RuntimeError::not_found(
                "execution_root_not_found",
                format!(
                    "path `{}` does not identify a registered execution root",
                    path.display()
                ),
            )
            .into()),
            _ => Err(RuntimeError::conflict(
                "execution_root_path_ambiguous",
                format!(
                    "path `{}` identifies multiple registered execution roots",
                    path.display()
                ),
            )
            .into()),
        }
    }

    pub(crate) async fn switch_workspace_target(
        &self,
        target: WorkspaceSwitchTarget,
        requested_cwd: Option<PathBuf>,
    ) -> Result<SwitchWorkspaceResult> {
        self.switch_workspace_target_with_project_recovery(target, requested_cwd, false)
            .await
    }

    pub(crate) async fn switch_workspace_target_with_project_recovery(
        &self,
        target: WorkspaceSwitchTarget,
        requested_cwd: Option<PathBuf>,
        operator_instruction: bool,
    ) -> Result<SwitchWorkspaceResult> {
        self.switch_workspace_target_with_access_and_project_recovery(
            target,
            requested_cwd,
            WorkspaceSwitchAccessRequest::default(),
            operator_instruction,
        )
        .await
    }

    pub(crate) async fn switch_workspace_target_with_access_and_project_recovery(
        &self,
        target: WorkspaceSwitchTarget,
        requested_cwd: Option<PathBuf>,
        access: WorkspaceSwitchAccessRequest,
        operator_instruction: bool,
    ) -> Result<SwitchWorkspaceResult> {
        // Reject explicit exclusivity requests or conflicting legacy/new
        // access parameters before any admission, recovery check, or mutation.
        access.validate_before_mutation()?;
        let _admission = self.execution_admission_lease()?;
        let state = self.agent_state().await?;
        if state.projection_recovery_pause.is_some() {
            let operator_recovery_confirmed = operator_instruction
                && super::workspace_recovery::confirmed_agent_home(&state).is_some();
            if !operator_recovery_confirmed {
                return Err(RuntimeError::policy(
                    "workspace_recovery_pause",
                "select a valid project root with SwitchWorkspace in an operator turn after confirming AgentHome recovery"
                )
                .into());
            }
        }
        let (workspace, execution_root, projection_kind, default_cwd, selected_root_id) =
            match target {
                WorkspaceSwitchTarget::WorkspaceId(workspace_id) => {
                    if workspace_id == AGENT_HOME_WORKSPACE_ID
                        || workspace_id == crate::types::agent_home_workspace_id(&state.id)
                    {
                        let resolved_intent =
                            access.resolve_intent(crate::system::WorkspaceUsageIntent::Read)?;
                        self.activate_agent_home(
                            resolved_intent.to_persisted_access_mode(),
                            requested_cwd.clone(),
                        )
                        .await?;
                        return self.switch_workspace_result("switched").await;
                    }
                    let workspace = self
                        .workspace_entry_for_use(&workspace_id)
                        .await?
                        .ok_or_else(|| {
                            RuntimeError::not_found(
                                "workspace_not_found",
                                format!("workspace `{workspace_id}` was not found"),
                            )
                        })?;
                    if !state
                        .attached_workspaces
                        .iter()
                        .any(|attached| attached == &workspace.workspace_id)
                    {
                        return Err(RuntimeError::conflict(
                            "workspace_not_attached",
                            format!("workspace `{workspace_id}` is not attached"),
                        )
                        .into());
                    }
                    (
                        workspace.clone(),
                        workspace.workspace_anchor.clone(),
                        WorkspaceProjectionKind::CanonicalRoot,
                        workspace.workspace_anchor,
                        None,
                    )
                }
                WorkspaceSwitchTarget::ExecutionRootId(execution_root_id) => {
                    let entry = self
                        .inner
                        .runtime_db
                        .execution_root_entries()
                        .get(&execution_root_id)?
                        .ok_or_else(|| {
                            RuntimeError::not_found(
                                "execution_root_not_found",
                                format!("execution root `{execution_root_id}` was not found"),
                            )
                        })?;
                    if entry.removed_at.is_some() {
                        return Err(RuntimeError::not_found(
                            "execution_root_removed",
                            format!("execution root `{execution_root_id}` was removed"),
                        )
                        .into());
                    }
                    if !state
                        .attached_workspaces
                        .iter()
                        .any(|attached| attached == &entry.workspace_id)
                    {
                        return Err(RuntimeError::conflict(
                            "workspace_not_attached",
                            format!(
                                "workspace `{}` is not attached; attach it before switching",
                                entry.workspace_id
                            ),
                        )
                        .into());
                    }
                    let workspace = self
                        .workspace_entry_for_use(&entry.workspace_id)
                        .await?
                        .ok_or_else(|| {
                            RuntimeError::not_found(
                                "workspace_not_found",
                                format!("workspace `{}` was not found", entry.workspace_id),
                            )
                        })?;
                    (
                        workspace,
                        entry.filesystem_path.clone(),
                        entry.root_kind,
                        entry.filesystem_path,
                        Some(entry.execution_root_id),
                    )
                }
                WorkspaceSwitchTarget::Path(path) => {
                    let (workspace, discovery) =
                        self.resolve_attached_workspace_path(&path, &state).await?;
                    let selected_root_id = self
                        .inner
                        .runtime_db
                        .execution_root_entries()
                        .active_for_workspace(&workspace.workspace_id)?
                        .into_iter()
                        .find(|entry| {
                            entry.root_kind == discovery.projection_kind
                                && entry.filesystem_path == discovery.execution_root
                        })
                        .map(|entry| entry.execution_root_id);
                    (
                        workspace,
                        discovery.execution_root,
                        discovery.projection_kind,
                        discovery.cwd,
                        selected_root_id,
                    )
                }
            };

        let default_intent = match projection_kind {
            WorkspaceProjectionKind::CanonicalRoot => crate::system::WorkspaceUsageIntent::Read,
            WorkspaceProjectionKind::GitWorktreeRoot => crate::system::WorkspaceUsageIntent::Write,
        };
        let resolved_intent = access.resolve_intent(default_intent)?;
        let persisted_access_mode = resolved_intent.to_persisted_access_mode();
        let cwd = requested_cwd.or(Some(default_cwd));
        let execution_root_id = match selected_root_id.as_ref() {
            Some(id) => id.clone(),
            None => Self::build_execution_root_id(
                &workspace.workspace_id,
                projection_kind,
                &execution_root,
            )?,
        };
        if state.active_workspace_entry.as_ref().is_some_and(|entry| {
            entry.execution_root_id == execution_root_id
                && entry.usage_intent() == resolved_intent
                && cwd.as_ref().is_none_or(|requested| requested == &entry.cwd)
        }) {
            let can_no_op = match projection_kind {
                WorkspaceProjectionKind::CanonicalRoot => self
                    .verify_canonical_target_for_execution(
                        Some(&workspace),
                        &execution_root_id,
                        &execution_root,
                        cwd.as_deref(),
                    )
                    .is_ok(),
                WorkspaceProjectionKind::GitWorktreeRoot => {
                    let fence_target =
                        crate::host_registry::CheckoutFenceTarget::from_root_id_and_path(
                            &execution_root_id,
                            &execution_root,
                        );
                    let _checkout_admission = match self.inner.host_bridge.as_ref() {
                        Some(bridge) => Some(bridge.enter_checkout_admission(&fence_target)?),
                        None => None,
                    };
                    let existing = selected_root_id
                        .as_deref()
                        .map(|id| self.inner.runtime_db.execution_root_entries().get(id))
                        .transpose()?
                        .flatten();
                    match existing {
                        Some(entry) => self
                            .verify_worktree_target_for_execution(
                                Some(&workspace),
                                Some(&entry),
                                None,
                                &state,
                                cwd.as_deref(),
                            )
                            .await
                            .is_ok(),
                        None => false,
                    }
                }
            };
            if can_no_op {
                return self.switch_workspace_result("no_op").await;
            }
        }

        match projection_kind {
            WorkspaceProjectionKind::CanonicalRoot => {
                self.verify_canonical_target_for_execution(
                    Some(&workspace),
                    &execution_root_id,
                    &execution_root,
                    cwd.as_deref(),
                )?;
                if state.projection_recovery_pause.is_some() {
                    // A directory alone is not evidence that an attached
                    // canonical project is still a usable repository.
                    self.git_worktree_records(&workspace).await?;
                }
                self.enter_workspace_with_project_switch(
                    &workspace,
                    WorkspaceProjectionKind::CanonicalRoot,
                    persisted_access_mode,
                    cwd,
                    None,
                    operator_instruction,
                )
                .await?;
            }
            WorkspaceProjectionKind::GitWorktreeRoot => {
                let mut fence_target =
                    crate::host_registry::CheckoutFenceTarget::from_root_id_and_path(
                        &execution_root_id,
                        &execution_root,
                    );
                if let Some(dir) = cwd.as_deref() {
                    fence_target = fence_target.with_path(dir);
                }
                let _checkout_admission = match self.inner.host_bridge.as_ref() {
                    Some(bridge) => Some(bridge.enter_checkout_admission(&fence_target)?),
                    None => None,
                };
                if let Some(existing_id) = selected_root_id.as_deref() {
                    if let Some(existing) = self
                        .inner
                        .runtime_db
                        .execution_root_entries()
                        .get(existing_id)?
                    {
                        self.verify_worktree_target_for_execution(
                            Some(&workspace),
                            Some(&existing),
                            None,
                            &state,
                            cwd.as_deref(),
                        )
                        .await?;
                    }
                } else {
                    self.verify_canonical_target_for_execution(
                        Some(&workspace),
                        &execution_root_id,
                        &execution_root,
                        cwd.as_deref(),
                    )?;
                }
                let records = self.git_worktree_records(&workspace).await?;
                let record = records
                    .iter()
                    .find(|record| record.path == execution_root)
                    .ok_or_else(|| {
                        build_unavailable_execution_root_error(UnavailableRootContext {
                            status: "unavailable",
                            reason: "directory_missing",
                            detail: Some("worktree is missing from live git state".into()),
                            execution_root_id: &execution_root_id,
                            execution_root: &execution_root,
                            workspace_id: Some(&workspace.workspace_id),
                            repo_path: Some(&workspace.workspace_anchor),
                            repo_name: workspace.repo_name.as_deref(),
                            branch: None,
                            branch_ref: None,
                            head_commit: None,
                            detached: false,
                        })
                    })?;
                let registered = self
                    .register_worktree_artifact(
                        &state.id,
                        &workspace,
                        record,
                        WorktreeProvenance::Discovered,
                        None,
                        None,
                    )
                    .await?;
                self.enter_existing_git_worktree_with_project_switch(
                    &workspace,
                    execution_root,
                    persisted_access_mode,
                    cwd,
                    registered.execution_root_id,
                    operator_instruction,
                )
                .await?;
            }
        }
        self.switch_workspace_result("switched").await
    }

    async fn switch_workspace_result(&self, disposition: &str) -> Result<SwitchWorkspaceResult> {
        let state = self.agent_state().await?;
        let effective_access = super::workspace::resolve_effective_workspace_access(&state, None);
        let active = state
            .active_workspace_entry
            .ok_or_else(|| anyhow!("agent has no active workspace"))?;
        let intent = active.usage_intent();
        let concurrent_write_warning = if intent == crate::system::WorkspaceUsageIntent::Write {
            let live_executions = self.current_live_executions().unwrap_or_default();
            let policy = super::workspace::WorkspaceUsageDisplayPolicy::for_agent(
                &state.id,
                state.attached_workspaces.iter().cloned(),
            );
            let query = super::workspace::WorkspaceUsageQuery::for_workspace(&active.workspace_id)
                .with_execution_root(&active.execution_root_id);
            super::workspace::query_workspace_display_usage(
                &self.inner.runtime_db,
                &query,
                &live_executions,
            )
            .ok()
            .and_then(|view| {
                super::workspace::display_usage_to_wire(view.project_for_display(&policy))
                    .concurrent_write_warning
            })
        } else {
            None
        };
        let summary_text = match concurrent_write_warning.as_deref() {
            Some(warning) => format!(
                "{disposition} active workspace projection (intent={}, exclusive=false); {warning}",
                crate::system::workspace_usage_intent_label(intent)
            ),
            None => format!(
                "{disposition} active workspace projection (intent={}, exclusive=false)",
                crate::system::workspace_usage_intent_label(intent)
            ),
        };
        Ok(SwitchWorkspaceResult {
            disposition: disposition.to_string(),
            workspace_id: active.workspace_id,
            workspace_anchor: active.workspace_anchor,
            execution_root_id: active.execution_root_id,
            execution_root: active.execution_root,
            cwd: active.cwd,
            projection_kind: active.projection_kind,
            intent: Some(intent),
            exclusive: Some(false),
            effective_access: Some(effective_access),
            access_mode: intent.to_wire_legacy_access_mode(),
            concurrent_write_warning,
            summary_text: Some(summary_text),
        })
    }

    pub async fn create_worktree_for_workspace(
        &self,
        workspace_id: &str,
        branch: &str,
        base_ref: &str,
        label: Option<&str>,
        activate: bool,
        on_existing: ExistingWorktreePolicy,
        path: Option<&str>,
    ) -> Result<CreateWorktreeResult> {
        let explicit_path = match path.map(str::trim).filter(|value| !value.is_empty()) {
            None => None,
            Some(value) => {
                if value.starts_with('~') {
                    return Err(RuntimeError::validation(
                        "worktree_path_invalid",
                        "worktree `path` must be absolute; `~` and environment variables are not expanded",
                    )
                    .into());
                }
                if !std::path::Path::new(value).is_absolute() {
                    return Err(RuntimeError::validation(
                        "worktree_path_invalid",
                        format!("worktree `path` must be an absolute filesystem path: `{value}`"),
                    )
                    .into());
                }
                Some(normalize_absolute_path(std::path::Path::new(value)))
            }
        };
        let _admission = self.execution_admission_lease()?;
        let state = self.agent_state().await?;
        if !state.execution_profile.supports_managed_worktrees {
            return Err(RuntimeError::policy(
                "managed_worktrees_disabled",
                "managed worktrees are disabled by the execution profile",
            )
            .into());
        }
        let workspace = self
            .workspace_entry_for_use(workspace_id)
            .await?
            .ok_or_else(|| {
                RuntimeError::not_found(
                    "workspace_not_found",
                    format!("workspace `{workspace_id}` was not found"),
                )
            })?;
        if !state
            .attached_workspaces
            .iter()
            .any(|attached| attached == &workspace.workspace_id)
        {
            return Err(RuntimeError::conflict(
                "workspace_not_attached",
                format!("workspace `{workspace_id}` is not attached"),
            )
            .into());
        }
        let base_commit = self
            .git_stdout(
                &workspace,
                &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
            )
            .await
            .map_err(|error| {
                RuntimeError::validation(
                    "worktree_base_ref_invalid",
                    format!(
                        "base_ref `{base_ref}` does not resolve to a commit in workspace `{workspace_id}`: {error}"
                    ),
                )
            })?;
        let branch_ref = format!("refs/heads/{branch}");
        let records = self.git_worktree_records(&workspace).await?;
        let matching = records
            .iter()
            .filter(|record| record.branch_ref.as_deref() == Some(branch_ref.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let branch_tip = self
            .git_optional_stdout(
                &workspace,
                &["rev-parse", "--verify", &format!("{branch_ref}^{{commit}}")],
            )
            .await?;

        if !matching.is_empty() {
            if matching.len() != 1 {
                return Ok(CreateWorktreeResult {
                    disposition: "conflict".into(),
                    created: false,
                    reused: false,
                    activated: false,
                    base_ref_applied: false,
                    requested_base_ref: base_ref.into(),
                    resolved_base_commit: base_commit,
                    branch: branch.into(),
                    branch_ref,
                    branch_tip,
                    execution_root_id: None,
                    worktree_path: None,
                    conflict: Some("multiple live worktrees match the requested branch".into()),
                    candidates: self.registered_candidates(workspace_id, &matching)?,
                    activation_error: None,
                    summary_text: Some("branch match is ambiguous; no state changed".into()),
                });
            }
            let record = &matching[0];
            if !record.path.is_dir() {
                return Ok(CreateWorktreeResult {
                    disposition: "conflict".into(),
                    created: false,
                    reused: false,
                    activated: false,
                    base_ref_applied: false,
                    requested_base_ref: base_ref.into(),
                    resolved_base_commit: base_commit,
                    branch: branch.into(),
                    branch_ref,
                    branch_tip,
                    execution_root_id: None,
                    worktree_path: Some(record.path.clone()),
                    conflict: Some("matching worktree backing path is missing".into()),
                    candidates: self.registered_candidates(workspace_id, &matching)?,
                    activation_error: None,
                    summary_text: Some("missing worktree path conflict; no state changed".into()),
                });
            }
            if record.path == workspace.workspace_anchor {
                return Ok(CreateWorktreeResult {
                    disposition: "conflict".into(),
                    created: false,
                    reused: false,
                    activated: false,
                    base_ref_applied: false,
                    requested_base_ref: base_ref.into(),
                    resolved_base_commit: base_commit,
                    branch: branch.into(),
                    branch_ref,
                    branch_tip,
                    execution_root_id: None,
                    worktree_path: Some(record.path.clone()),
                    conflict: Some("branch is checked out by the canonical workspace".into()),
                    candidates: Vec::new(),
                    activation_error: None,
                    summary_text: Some(
                        "canonical checkout already uses branch; no state changed".into(),
                    ),
                });
            }
            if on_existing == ExistingWorktreePolicy::Error {
                return Ok(CreateWorktreeResult {
                    disposition: "already_exists".into(),
                    created: false,
                    reused: false,
                    activated: false,
                    base_ref_applied: false,
                    requested_base_ref: base_ref.into(),
                    resolved_base_commit: base_commit,
                    branch: branch.into(),
                    branch_ref,
                    branch_tip,
                    execution_root_id: None,
                    worktree_path: Some(record.path.clone()),
                    conflict: Some("matching live worktree already exists".into()),
                    candidates: Vec::new(),
                    activation_error: None,
                    summary_text: Some("create-only policy rejected existing worktree".into()),
                });
            }
            if let Some(explicit) = &explicit_path {
                if normalize_absolute_path(&record.path) != *explicit {
                    return Ok(CreateWorktreeResult {
                        disposition: "conflict".into(),
                        created: false,
                        reused: false,
                        activated: false,
                        base_ref_applied: false,
                        requested_base_ref: base_ref.into(),
                        resolved_base_commit: base_commit,
                        branch: branch.into(),
                        branch_ref,
                        branch_tip,
                        execution_root_id: None,
                        worktree_path: Some(record.path.clone()),
                        conflict: Some(
                            "requested path does not match the live worktree for the branch".into(),
                        ),
                        candidates: self.registered_candidates(workspace_id, &matching)?,
                        activation_error: None,
                        summary_text: Some(
                            "explicit path mismatch with the reusable worktree; no state changed"
                                .into(),
                        ),
                    });
                }
            }
            let entry = self
                .register_worktree_artifact(
                    &state.id,
                    &workspace,
                    record,
                    WorktreeProvenance::Discovered,
                    Some(base_ref),
                    Some(&base_commit),
                )
                .await?;
            let activation_error = if activate {
                self.switch_workspace_target(
                    WorkspaceSwitchTarget::ExecutionRootId(entry.execution_root_id.clone()),
                    None,
                )
                .await
                .err()
                .map(|error| error.to_string())
            } else {
                None
            };
            return Ok(CreateWorktreeResult {
                disposition: "reused".into(),
                created: false,
                reused: true,
                activated: activate && activation_error.is_none(),
                base_ref_applied: false,
                requested_base_ref: base_ref.into(),
                resolved_base_commit: base_commit,
                branch: branch.into(),
                branch_ref,
                branch_tip: record.head.clone().or(branch_tip),
                execution_root_id: Some(entry.execution_root_id),
                worktree_path: Some(record.path.clone()),
                conflict: None,
                candidates: Vec::new(),
                activation_error,
                summary_text: Some(
                    "reused the unique live linked worktree without applying base_ref".into(),
                ),
            });
        }

        if branch_tip.is_some() {
            return Ok(CreateWorktreeResult {
                disposition: "conflict".into(),
                created: false,
                reused: false,
                activated: false,
                base_ref_applied: false,
                requested_base_ref: base_ref.into(),
                resolved_base_commit: base_commit,
                branch: branch.into(),
                branch_ref,
                branch_tip,
                execution_root_id: None,
                worktree_path: None,
                conflict: Some("branch exists without a live linked worktree".into()),
                candidates: Vec::new(),
                activation_error: None,
                summary_text: Some("branch-only conflict; no state changed".into()),
            });
        }

        let worktree_path = match &explicit_path {
            Some(explicit) => {
                if let Some(conflict) =
                    self.explicit_path_conflict(explicit, &workspace, &records)?
                {
                    return Ok(CreateWorktreeResult {
                        disposition: "conflict".into(),
                        created: false,
                        reused: false,
                        activated: false,
                        base_ref_applied: false,
                        requested_base_ref: base_ref.into(),
                        resolved_base_commit: base_commit,
                        branch: branch.into(),
                        branch_ref,
                        branch_tip,
                        execution_root_id: None,
                        worktree_path: Some(explicit.clone()),
                        conflict: Some(conflict),
                        candidates: Vec::new(),
                        activation_error: None,
                        summary_text: Some("explicit target rejected; no state changed".into()),
                    });
                }
                if let Some(parent) = explicit.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                explicit.clone()
            }
            None => {
                let repo_name = workspace
                    .workspace_anchor
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("repo");
                let managed_root = workspace
                    .workspace_anchor
                    .parent()
                    .unwrap_or(workspace.workspace_anchor.as_path())
                    .join(format!(".holon-worktrees-{repo_name}"));
                std::fs::create_dir_all(&managed_root)?;
                let readable = label.unwrap_or(branch);
                managed_root.join(format!(
                    "{}-{}",
                    sanitize_label(readable),
                    crate::ids::runtime_id("wt")
                ))
            }
        };
        let output = self
            .run_git(
                &workspace,
                &[
                    OsString::from("worktree"),
                    OsString::from("add"),
                    OsString::from("-b"),
                    OsString::from(branch),
                    worktree_path.as_os_str().to_os_string(),
                    OsString::from(&base_commit),
                ],
                Some(workspace.workspace_anchor.clone()),
            )
            .await?;
        if !output.success {
            return Err(anyhow!("git worktree add failed: {}", output.stderr));
        }
        let record = self
            .git_worktree_records(&workspace)
            .await?
            .into_iter()
            .find(|record| record.path == worktree_path)
            .ok_or_else(|| anyhow!("created worktree was not reported by git"))?;
        let entry = self
            .register_worktree_artifact(
                &state.id,
                &workspace,
                &record,
                WorktreeProvenance::RuntimeCreated,
                Some(base_ref),
                Some(&base_commit),
            )
            .await?;
        let activation_error = if activate {
            self.switch_workspace_target(
                WorkspaceSwitchTarget::ExecutionRootId(entry.execution_root_id.clone()),
                None,
            )
            .await
            .err()
            .map(|error| error.to_string())
        } else {
            None
        };
        let mut audit_payload = serde_json::json!({
            "workspace_id": workspace.workspace_id,
            "execution_root_id": entry.execution_root_id,
            "branch": branch,
            "requested_base_ref": base_ref,
            "resolved_base_commit": base_commit,
            "activated": activate && activation_error.is_none(),
        });
        if let Some(explicit) = &explicit_path {
            audit_payload["requested_path"] = explicit.to_string_lossy().into();
        }
        self.append_audit_event("worktree_created", audit_payload)
            .await?;
        Ok(CreateWorktreeResult {
            disposition: "created".into(),
            created: true,
            reused: false,
            activated: activate && activation_error.is_none(),
            base_ref_applied: true,
            requested_base_ref: base_ref.into(),
            resolved_base_commit: base_commit,
            branch: branch.into(),
            branch_ref,
            branch_tip: record.head,
            execution_root_id: Some(entry.execution_root_id),
            worktree_path: Some(worktree_path),
            conflict: None,
            candidates: Vec::new(),
            activation_error,
            summary_text: Some("created and registered linked worktree".into()),
        })
    }

    pub(crate) async fn remove_registered_worktree(
        &self,
        execution_root_id: &str,
        return_to: Option<&str>,
        branch_policy: WorktreeBranchPolicy,
        merged_into: Option<&str>,
    ) -> Result<RemoveWorktreeResult> {
        self.remove_registered_worktree_selector(
            Some(execution_root_id),
            None,
            return_to,
            branch_policy,
            merged_into,
        )
        .await
    }

    /// Cleanup of a newly registered checkout after activation is known not
    /// to have committed. Unlike operator removal, this never switches roots
    /// or touches the branch.
    pub(super) async fn rollback_unactivated_worktree(
        &self,
        workspace: &WorkspaceEntry,
        execution_root_id: &str,
    ) -> Result<()> {
        let db = &self.inner.runtime_db;
        let root = db
            .execution_root_entries()
            .get(execution_root_id)?
            .context("unactivated worktree registration is missing")?;
        let fence_target = crate::host_registry::CheckoutFenceTarget::from_root_entry(&root);
        let _lease = match self.inner.host_bridge.as_ref() {
            Some(bridge) => Some(bridge.reserve_real_reference_cleanup_lease(
                &fence_target,
                |live_executions| {
                    db.execution_root_entries().check_worktree_real_references(
                        &root,
                        live_executions,
                        super::workspace::WorktreeCleanupAllowance::None,
                    )
                },
            )?),
            None => None,
        };
        let live_executions = self
            .inner
            .host_bridge
            .as_ref()
            .map(|bridge| bridge.live_execution_observations())
            .transpose()?
            .unwrap_or_default();
        let evidence =
            &super::worktree_evidence::prepare_physical_removal_with_task_real_references(
                db,
                workspace,
                &root,
                false,
                None,
                &live_executions,
            )?;
        let path = root
            .filesystem_path
            .to_str()
            .context("worktree path is not UTF-8")?;
        self.git_stdout(workspace, &["worktree", "remove", path])
            .await?;
        let live_executions = self
            .inner
            .host_bridge
            .as_ref()
            .map(|bridge| bridge.live_execution_observations())
            .transpose()?
            .unwrap_or_default();
        super::worktree_evidence::archive_absent_with_task_real_references(
            db,
            workspace,
            evidence,
            None,
            &live_executions,
        )?;
        self.workspace_state_git_cache()
            .invalidate_workspace(&workspace.workspace_id);
        Ok(())
    }

    async fn explicit_removal_record(
        &self,
        workspace: &WorkspaceEntry,
        entry: &ExecutionRootEntry,
    ) -> Result<GitWorktreeRecord> {
        let mismatch = || LifecycleRejection::CheckoutIdentityMismatch.into_error();
        let metadata = entry.worktree.as_ref().ok_or_else(mismatch)?;
        let mut matches = self
            .git_worktree_records(workspace)
            .await
            .map_err(|_| mismatch())?
            .into_iter()
            .filter(|record| record.path == entry.filesystem_path);
        let record = matches.next().ok_or_else(mismatch)?;
        if matches.next().is_some()
            || metadata.branch_ref != record.branch_ref
            || metadata.detached != record.detached
        {
            return Err(mismatch());
        }
        if record.locked.is_some() {
            return Err(LifecycleRejection::WorktreeLocked.into_error());
        }
        Ok(record)
    }

    fn current_live_executions(
        &self,
    ) -> Result<Vec<super::workspace::WorkspaceExecutionObservation>> {
        match self.inner.host_bridge.as_ref() {
            Some(bridge) => bridge.live_execution_observations(),
            None => Ok(Vec::new()),
        }
    }

    async fn recheck_explicit_removal(
        &self,
        workspace: &WorkspaceEntry,
        entry: &ExecutionRootEntry,
        record: &GitWorktreeRecord,
        current: &CurrentCheckout,
        caller_self_turn: Option<super::workspace::WorktreeCleanupSelfTurn<'_>>,
    ) -> Result<()> {
        #[cfg(all(test, holon_lib_test_shard = "a"))]
        let _ = BEFORE_REMOVAL_RECHECK.try_with(|hook| hook(entry));
        if self.explicit_removal_record(workspace, entry).await?.head != record.head
            || !self
                .removal_dirty_files(workspace, &record.path)
                .await?
                .is_empty()
        {
            return Err(LifecycleRejection::CheckoutIdentityMismatch.into_error());
        }
        let live = CurrentCheckout::inspect(workspace, entry)
            .map_err(|_| LifecycleRejection::CheckoutIdentityMismatch.into_error())?;
        if live != *current {
            return Err(LifecycleRejection::WorktreeGenerationMismatch.into_error());
        }
        let live_executions = self.current_live_executions()?;
        let allowance = super::workspace::WorktreeCleanupAllowance::ExplicitRemove {
            caller_self_turn,
            allow_caller_active_selection: None,
        };
        self.inner
            .runtime_db
            .execution_root_entries()
            .check_worktree_real_references(entry, &live_executions, allowance)
            .map_err(|_| LifecycleRejection::WorktreeOccupied.into_error())
    }

    async fn validate_return_to_preflight(
        &self,
        state: &AgentState,
        removing_entry: &ExecutionRootEntry,
        return_to: &str,
    ) -> Result<WorkspaceSwitchTarget> {
        if state.projection_recovery_pause.is_some() {
            return Err(RuntimeError::policy(
                "workspace_recovery_pause",
                "select a valid project root with SwitchWorkspace in an operator turn after confirming AgentHome recovery",
            )
            .into());
        }
        if return_to == removing_entry.execution_root_id {
            return Err(RuntimeError::validation(
                "worktree_return_to_same_root",
                "return_to must select a different execution root",
            )
            .into());
        }
        let target = match return_to {
            "canonical" => {
                if !state
                    .attached_workspaces
                    .contains(&removing_entry.workspace_id)
                {
                    return Err(RuntimeError::conflict(
                        "workspace_not_attached",
                        format!(
                            "workspace `{}` is not attached",
                            removing_entry.workspace_id
                        ),
                    )
                    .into());
                }
                let _workspace = self
                    .workspace_entry_for_use(&removing_entry.workspace_id)
                    .await?
                    .ok_or_else(|| {
                        RuntimeError::not_found(
                            "workspace_not_found",
                            format!("workspace `{}` was not found", removing_entry.workspace_id),
                        )
                    })?;
                WorkspaceSwitchTarget::WorkspaceId(removing_entry.workspace_id.clone())
            }
            "agent_home" => {
                super::workspace_recovery::checked_agent_home(
                    self.inner.storage.data_dir(),
                    &state.id,
                )?;
                WorkspaceSwitchTarget::WorkspaceId(AGENT_HOME_WORKSPACE_ID.into())
            }
            return_to => {
                if let Some(return_entry) = self
                    .inner
                    .runtime_db
                    .execution_root_entries()
                    .get(return_to)?
                {
                    if return_entry.removed_at.is_some() {
                        return Err(RuntimeError::not_found(
                            "execution_root_removed",
                            format!("return_to execution root `{return_to}` was removed"),
                        )
                        .into());
                    }
                    if return_entry.execution_root_id == removing_entry.execution_root_id
                        || super::workspace::path_matches_checkout(
                            &return_entry.filesystem_path,
                            &removing_entry.filesystem_path,
                        )
                    {
                        return Err(RuntimeError::validation(
                            "worktree_return_to_same_root",
                            "return_to must select a different execution root",
                        )
                        .into());
                    }
                    if !state
                        .attached_workspaces
                        .contains(&return_entry.workspace_id)
                    {
                        return Err(RuntimeError::conflict(
                            "workspace_not_attached",
                            format!(
                                "workspace `{}` is not attached; attach it before switching",
                                return_entry.workspace_id
                            ),
                        )
                        .into());
                    }
                    let return_workspace = self
                        .workspace_entry_for_use(&return_entry.workspace_id)
                        .await?
                        .ok_or_else(|| {
                            RuntimeError::not_found(
                                "workspace_not_found",
                                format!("workspace `{}` was not found", return_entry.workspace_id),
                            )
                        })?;
                    if return_entry.root_kind == WorkspaceProjectionKind::GitWorktreeRoot {
                        if return_entry.worktree.as_ref().is_some_and(|tree| {
                            tree.removal_intent.is_some()
                                || super::worktree_evidence::has_legacy_removal_intent(tree)
                        }) {
                            return Err(RuntimeError::conflict(
                                "worktree_return_to_removing",
                                format!(
                                    "return_to execution root `{return_to}` has a pending removal"
                                ),
                            )
                            .into());
                        }
                        if let Some(bridge) = self.inner.host_bridge.as_ref() {
                            if bridge.has_active_cleanup_lease(
                                &crate::host_registry::CheckoutFenceTarget::from_root_entry(
                                    &return_entry,
                                ),
                            )? {
                                return Err(RuntimeError::conflict(
                                    "worktree_return_to_removing",
                                    format!(
                                        "return_to execution root `{return_to}` is being removed"
                                    ),
                                )
                                .into());
                            }
                        }
                        let records = self.git_worktree_records(&return_workspace).await?;
                        if !records
                            .iter()
                            .any(|record| record.path == return_entry.filesystem_path)
                        {
                            return Err(RuntimeError::conflict(
                                "worktree_return_to_unavailable",
                                format!(
                                    "return_to worktree `{return_to}` is missing from live git state"
                                ),
                            )
                            .into());
                        }
                    }
                    WorkspaceSwitchTarget::ExecutionRootId(return_entry.execution_root_id)
                } else {
                    let (return_workspace, discovery) = self
                        .resolve_attached_workspace_path(Path::new(return_to), state)
                        .await?;
                    if super::workspace::path_matches_checkout(
                        &discovery.execution_root,
                        &removing_entry.filesystem_path,
                    ) {
                        return Err(RuntimeError::validation(
                            "worktree_return_to_same_root",
                            "return_to must select a different execution root",
                        )
                        .into());
                    }
                    match discovery.projection_kind {
                        WorkspaceProjectionKind::CanonicalRoot => {
                            WorkspaceSwitchTarget::WorkspaceId(return_workspace.workspace_id)
                        }
                        WorkspaceProjectionKind::GitWorktreeRoot => {
                            let return_entry = self
                                .resolve_registered_execution_root_path(Path::new(return_to), state)
                                .await?;
                            if return_entry.execution_root_id == removing_entry.execution_root_id
                                || super::workspace::path_matches_checkout(
                                    &return_entry.filesystem_path,
                                    &removing_entry.filesystem_path,
                                )
                            {
                                return Err(RuntimeError::validation(
                                    "worktree_return_to_same_root",
                                    "return_to must select a different execution root",
                                )
                                .into());
                            }
                            if return_entry.worktree.as_ref().is_some_and(|tree| {
                                tree.removal_intent.is_some()
                                    || super::worktree_evidence::has_legacy_removal_intent(tree)
                            }) {
                                return Err(RuntimeError::conflict(
                                    "worktree_return_to_removing",
                                    format!(
                                        "return_to worktree `{return_to}` has a pending removal"
                                    ),
                                )
                                .into());
                            }
                            if let Some(bridge) = self.inner.host_bridge.as_ref() {
                                if bridge.has_active_cleanup_lease(
                                    &crate::host_registry::CheckoutFenceTarget::from_root_entry(
                                        &return_entry,
                                    ),
                                )? {
                                    return Err(RuntimeError::conflict(
                                        "worktree_return_to_removing",
                                        format!(
                                            "return_to worktree `{return_to}` is being removed"
                                        ),
                                    )
                                    .into());
                                }
                            }
                            let records = self.git_worktree_records(&return_workspace).await?;
                            if !records
                                .iter()
                                .any(|record| record.path == return_entry.filesystem_path)
                            {
                                return Err(RuntimeError::conflict(
                                    "worktree_return_to_unavailable",
                                    format!(
                                        "return_to worktree `{return_to}` is missing from live git state"
                                    ),
                                )
                                .into());
                            }
                            WorkspaceSwitchTarget::ExecutionRootId(return_entry.execution_root_id)
                        }
                    }
                }
            }
        };
        Ok(target)
    }

    pub(crate) async fn remove_registered_worktree_selector(
        &self,
        execution_root_id: Option<&str>,
        path: Option<&Path>,
        return_to: Option<&str>,
        branch_policy: WorktreeBranchPolicy,
        merged_into: Option<&str>,
    ) -> Result<RemoveWorktreeResult> {
        self.remove_registered_worktree_selector_inner(
            execution_root_id,
            path,
            return_to,
            branch_policy,
            merged_into,
            false,
        )
        .await
    }

    pub(crate) async fn remove_registered_worktree_for_self_tool(
        &self,
        execution_root_id: Option<&str>,
        path: Option<&Path>,
        return_to: Option<&str>,
        branch_policy: WorktreeBranchPolicy,
        merged_into: Option<&str>,
    ) -> Result<RemoveWorktreeResult> {
        self.remove_registered_worktree_selector_inner(
            execution_root_id,
            path,
            return_to,
            branch_policy,
            merged_into,
            true,
        )
        .await
    }

    async fn remove_registered_worktree_selector_inner(
        &self,
        execution_root_id: Option<&str>,
        path: Option<&Path>,
        return_to: Option<&str>,
        branch_policy: WorktreeBranchPolicy,
        merged_into: Option<&str>,
        from_self_tool: bool,
    ) -> Result<RemoveWorktreeResult> {
        let _admission = self.execution_admission_lease()?;
        let state = self.agent_state().await?;
        let caller_incarnation = self.instance_incarnation();
        let caller_self_turn = from_self_tool.then(|| super::workspace::WorktreeCleanupSelfTurn {
            agent_id: state.id.as_str(),
            incarnation: caller_incarnation,
            run_id: state.current_run_id.as_deref(),
            turn_id: state
                .current_execution_binding
                .as_ref()
                .map(|binding| binding.turn_id.as_str()),
        });
        let resolved_execution_root_id = match (execution_root_id, path) {
            (Some(execution_root_id), None) => execution_root_id.to_string(),
            (None, Some(path)) => {
                self.resolve_registered_execution_root_path(path, &state)
                    .await?
                    .execution_root_id
            }
            (Some(_), Some(_)) => {
                return Err(RuntimeError::validation(
                    "worktree_remove_selector_conflict",
                    "exactly one of `execution_root_id` or `path` must be provided",
                )
                .into());
            }
            (None, None) => {
                return Err(RuntimeError::validation(
                    "worktree_remove_selector_required",
                    "one of `execution_root_id` or `path` must be provided",
                )
                .into());
            }
        };

        let mut entry = self
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&resolved_execution_root_id)?
            .ok_or_else(|| {
                RuntimeError::not_found(
                    "execution_root_not_found",
                    format!(
                    "execution root `{resolved_execution_root_id}` was not found; verify                      read-only via workspace registration and `git worktree list`; legacy roots                      without registration are not removed automatically (#4770 rule 5)"
                )
                )
            })?;
        if entry.root_kind != WorkspaceProjectionKind::GitWorktreeRoot {
            return Err(RuntimeError::validation(
                "canonical_root_not_removable",
                "canonical workspace roots cannot be removed",
            )
            .into());
        }
        if !state.attached_workspaces.contains(&entry.workspace_id) {
            return Err(RuntimeError::conflict(
                "workspace_not_attached",
                format!(
                    "workspace `{}` is not attached to agent `{}`",
                    entry.workspace_id, state.id
                ),
            )
            .into());
        }
        if entry.removed_at.is_some() {
            return Ok(RemoveWorktreeResult {
                execution_root_id: resolved_execution_root_id.clone(),
                disposition: "already_removed".into(),
                switched: false,
                removed: false,
                branch_deleted: false,
                branch: entry
                    .worktree
                    .as_ref()
                    .and_then(|worktree| worktree.branch.clone()),
                branch_tip: entry
                    .worktree
                    .as_ref()
                    .and_then(|worktree| worktree.head_commit.clone()),
                changed_files: Vec::new(),
                error: None,
                branch_retained_reason: None,
                summary_text: Some("worktree was already removed".into()),
            });
        }
        let workspace = self
            .workspace_entry_for_use(&entry.workspace_id)
            .await?
            .ok_or_else(|| {
                RuntimeError::not_found(
                    "workspace_not_found",
                    format!("workspace `{}` was not found", entry.workspace_id),
                )
            })?;
        let fence_target = crate::host_registry::CheckoutFenceTarget::from_root_entry(&entry);
        let post_switch_allowance = super::workspace::WorktreeCleanupAllowance::ExplicitRemove {
            caller_self_turn,
            allow_caller_active_selection: None,
        };
        if super::worktree_evidence::path_is_absent(&entry)
            .map_err(|_| LifecycleRejection::CheckoutIdentityMismatch.into_error())?
        {
            if execution_root_id.is_none() {
                return Err(RuntimeError::validation(
                    "worktree_retire_requires_execution_root_id",
                    "missing worktrees may only be retired by execution_root_id",
                )
                .into());
            }
            if branch_policy != WorktreeBranchPolicy::Keep {
                return Err(RuntimeError::validation(
                    "worktree_retire_requires_branch_keep",
                    "registry-only retirement cannot delete a branch",
                )
                .into());
            }
            let _lease = match self.inner.host_bridge.as_ref() {
                Some(bridge) => Some(
                    bridge
                        .reserve_real_reference_cleanup_lease(&fence_target, |live_executions| {
                            self.inner
                                .runtime_db
                                .execution_root_entries()
                                .check_worktree_real_references(
                                    &entry,
                                    live_executions,
                                    post_switch_allowance,
                                )
                        })
                        .map_err(|_| LifecycleRejection::WorktreeOccupied.into_error())?,
                ),
                None => None,
            };
            let live_executions = self.current_live_executions()?;
            super::worktree_evidence::archive_absent_explicit_real_references(
                &self.inner.runtime_db,
                &workspace,
                &entry,
                &live_executions,
                post_switch_allowance,
            )?;
            self.workspace_state_git_cache()
                .invalidate_workspace(&workspace.workspace_id);
            return Ok(RemoveWorktreeResult {
                execution_root_id: resolved_execution_root_id,
                disposition: "retired_registration".into(),
                switched: false,
                removed: false,
                branch_deleted: false,
                branch: None,
                branch_tip: None,
                changed_files: Vec::new(),
                error: None,
                branch_retained_reason: None,
                summary_text: Some("only the registration was retired; no filesystem, Git metadata or branch changes".into()),
            });
        }
        let current = CurrentCheckout::inspect(&workspace, &entry)
            .map_err(|_| LifecycleRejection::CheckoutIdentityMismatch.into_error())?;
        let active_target = state.active_workspace_entry.as_ref().is_some_and(|active| {
            active.execution_root_id == resolved_execution_root_id
                || super::workspace::path_matches_checkout(
                    &active.execution_root,
                    &entry.filesystem_path,
                )
                || super::workspace::path_matches_checkout(&active.cwd, &entry.filesystem_path)
        });
        let return_target = if active_target {
            let return_to =
                return_to.ok_or_else(|| LifecycleRejection::ReturnToRequired.into_error())?;
            Some(
                self.validate_return_to_preflight(&state, &entry, return_to)
                    .await?,
            )
        } else {
            None
        };

        // Read-only reference preflight using `#5840`'s internal `WorkspaceUsageView`
        // (never consulting legacy `workspace_occupancies`). Fails before any
        // `return_to` switch when another holder, nonterminal task, switched-away
        // execution, cancelling/exit-unknown execution, or incomplete reference exists.
        let preflight_live_executions = self.current_live_executions()?;
        let preflight_allowance = super::workspace::WorktreeCleanupAllowance::ExplicitRemove {
            caller_self_turn,
            allow_caller_active_selection: active_target.then_some((
                state.id.as_str(),
                caller_incarnation,
                resolved_execution_root_id.as_str(),
            )),
        };
        self.inner
            .runtime_db
            .execution_root_entries()
            .check_worktree_real_references(&entry, &preflight_live_executions, preflight_allowance)
            .map_err(|_| LifecycleRejection::WorktreeOccupied.into_error())?;

        let record = self.explicit_removal_record(&workspace, &entry).await?;
        let changed_files = self.removal_dirty_files(&workspace, &record.path).await?;
        if !changed_files.is_empty() {
            update_cleanup_evidence(&mut entry, "retained_dirty", changed_files.clone(), None);
            self.inner
                .runtime_db
                .execution_root_entries()
                .upsert(&entry)?;
            self.workspace_state_git_cache()
                .invalidate_workspace(&workspace.workspace_id);
            self.append_audit_event(
                "worktree_cleanup_retained",
                serde_json::json!({
                    "execution_root_id": &resolved_execution_root_id,
                    "changed_files": changed_files,
                }),
            )
            .await?;
            return Ok(RemoveWorktreeResult {
                execution_root_id: resolved_execution_root_id.clone(),
                disposition: "retained_dirty".into(),
                switched: false,
                removed: false,
                branch_deleted: false,
                branch: entry
                    .worktree
                    .as_ref()
                    .and_then(|worktree| worktree.branch.clone()),
                branch_tip: record.head,
                changed_files,
                error: None,
                branch_retained_reason: None,
                summary_text: Some("dirty worktree retained".into()),
            });
        }

        let branch = record.branch_ref.as_deref().and_then(short_branch_name);
        let tip = record.head.clone();
        let mut branch_retained_reason = None;
        if record.detached && merged_into.is_none() {
            return Err(RuntimeError::validation(
                "worktree_detached_head_requires_merged_into",
                "detached HEAD removal requires `merged_into` reachability proof",
            )
            .into());
        }
        if branch_policy == WorktreeBranchPolicy::DeleteIfMerged || record.detached {
            let merged_into =
                merged_into.ok_or_else(|| LifecycleRejection::MergedIntoRequired.into_error())?;
            let tip = tip
                .as_deref()
                .ok_or_else(|| anyhow!("worktree HEAD commit is unavailable"))?;
            if !self
                .git_success(
                    &workspace,
                    &["merge-base", "--is-ancestor", tip, merged_into],
                )
                .await?
            {
                if record.detached {
                    return Err(RuntimeError::conflict(
                        "worktree_not_merged_into_ref",
                        format!(
                            "worktree HEAD is not merged into `{merged_into}`; artifact retained"
                        ),
                    )
                    .into());
                }
                branch_retained_reason = Some("not_ancestor_of_merged_into".to_string());
            }
        }

        let switched = if let Some(target) = return_target {
            self.switch_workspace_target(target, None).await?;
            true
        } else {
            false
        };
        let rows = self.inner.runtime_db.execution_root_entries();
        let _cleanup_lease = match self.inner.host_bridge.as_ref() {
            Some(bridge) => Some(
                bridge
                    .reserve_real_reference_cleanup_lease(&fence_target, |live_executions| {
                        rows.check_worktree_real_references(
                            &entry,
                            live_executions,
                            post_switch_allowance,
                        )
                    })
                    .map_err(|_| LifecycleRejection::WorktreeOccupied.into_error())?,
            ),
            None => None,
        };
        self.recheck_explicit_removal(&workspace, &entry, &record, &current, caller_self_turn)
            .await?;
        let live_executions = self.current_live_executions()?;
        let intent = rows
            .begin_explicit_worktree_removal_with_real_references(
                &entry,
                &live_executions,
                post_switch_allowance,
            )
            .map_err(|_| LifecycleRejection::WorktreeOccupied.into_error())?;
        self.recheck_explicit_removal(&workspace, &intent, &record, &current, caller_self_turn)
            .await?;
        let remove = self
            .run_git(
                &workspace,
                &[
                    OsString::from("worktree"),
                    OsString::from("remove"),
                    entry.filesystem_path.as_os_str().to_os_string(),
                ],
                Some(workspace.workspace_anchor.clone()),
            )
            .await?;
        if !remove.success {
            return Ok(RemoveWorktreeResult {
                execution_root_id: resolved_execution_root_id.clone(),
                disposition: "failed".into(),
                switched,
                removed: false,
                branch_deleted: false,
                branch: branch.map(ToString::to_string),
                branch_tip: tip,
                changed_files: Vec::new(),
                error: Some(remove.stderr),
                branch_retained_reason: None,
                summary_text: Some("git refused worktree removal; artifact retained".into()),
            });
        }

        let live_executions = self.current_live_executions()?;
        current.archive_removed_with_real_references(
            &self.inner.runtime_db,
            &workspace,
            &intent,
            &live_executions,
            post_switch_allowance,
        )?;
        self.workspace_state_git_cache()
            .invalidate_workspace(&workspace.workspace_id);
        let mut branch_deleted = false;
        if branch_policy == WorktreeBranchPolicy::DeleteIfMerged && branch_retained_reason.is_none()
        {
            if let (Some(branch_ref), Some(tip)) = (record.branch_ref.as_deref(), tip.as_deref()) {
                let delete = self
                    .run_git(
                        &workspace,
                        &[
                            OsString::from("update-ref"),
                            OsString::from("-d"),
                            OsString::from(branch_ref),
                            OsString::from(tip),
                        ],
                        Some(workspace.workspace_anchor.clone()),
                    )
                    .await?;
                if !delete.success {
                    return Ok(RemoveWorktreeResult {
                        execution_root_id: resolved_execution_root_id.clone(),
                        disposition: "removed_branch_retained".into(),
                        switched,
                        removed: true,
                        branch_deleted: false,
                        branch: branch.map(ToString::to_string),
                        branch_tip: Some(tip.to_string()),
                        changed_files: Vec::new(),
                        error: Some(delete.stderr),
                        branch_retained_reason: Some("branch_deletion_failed".into()),
                        summary_text: Some(
                            "worktree removed but branch deletion failed safely".into(),
                        ),
                    });
                }
                branch_deleted = true;
            }
        }
        self.append_audit_event(
            "worktree_cleanup_removed",
            serde_json::json!({
                "execution_root_id": &resolved_execution_root_id,
                "branch": branch,
                "branch_deleted": branch_deleted,
                "branch_retained_reason": branch_retained_reason,
            }),
        )
        .await?;
        let branch_retained = branch_retained_reason.is_some();
        Ok(RemoveWorktreeResult {
            execution_root_id: resolved_execution_root_id,
            disposition: if branch_retained {
                "removed_branch_retained".into()
            } else {
                "removed".into()
            },
            switched,
            removed: true,
            branch_deleted,
            branch: branch.map(ToString::to_string),
            branch_tip: tip,
            changed_files: Vec::new(),
            error: None,
            branch_retained_reason,
            summary_text: Some(if branch_retained {
                "worktree removed; branch retained because merge reachability could not be proven"
                    .into()
            } else {
                "worktree removed safely".into()
            }),
        })
    }

    fn registered_candidates(
        &self,
        workspace_id: &str,
        records: &[GitWorktreeRecord],
    ) -> Result<Vec<ExecutionRootEntry>> {
        let paths = records
            .iter()
            .map(|record| record.path.as_path())
            .collect::<HashSet<_>>();
        Ok(self
            .inner
            .runtime_db
            .execution_root_entries()
            .active_for_workspace(workspace_id)?
            .into_iter()
            .filter(|entry| paths.contains(entry.filesystem_path.as_path()))
            .collect())
    }

    fn explicit_path_conflict(
        &self,
        explicit: &std::path::Path,
        workspace: &WorkspaceEntry,
        records: &[GitWorktreeRecord],
    ) -> Result<Option<String>> {
        if normalize_absolute_path(&workspace.workspace_anchor) == *explicit {
            return Ok(Some(
                "explicit target path conflicts with the canonical workspace root".into(),
            ));
        }
        if records
            .iter()
            .any(|record| normalize_absolute_path(&record.path) == *explicit)
        {
            return Ok(Some(
                "explicit target path conflicts with an existing worktree".into(),
            ));
        }
        let registered = self
            .inner
            .runtime_db
            .execution_root_entries()
            .active_for_workspace(&workspace.workspace_id)?;
        if registered
            .iter()
            .any(|entry| normalize_absolute_path(&entry.filesystem_path) == *explicit)
        {
            return Ok(Some(
                "explicit target path conflicts with a registered execution root".into(),
            ));
        }
        if std::fs::symlink_metadata(explicit).is_ok() {
            return Ok(Some("explicit target path already exists".into()));
        }
        Ok(None)
    }

    pub(super) async fn register_new_task_worktree(
        &self,
        state: &AgentState,
        path: &Path,
        branch: &str,
    ) -> Result<super::TaskWorktreeRegistration> {
        let binding = state
            .active_workspace_entry
            .as_ref()
            .context("missing task workspace")?;
        let workspace = self
            .workspace_entry_for_use(&binding.workspace_id)
            .await?
            .context("task workspace is not registered")?;
        let path = crate::system::workspace::normalize_path(path)?;
        let branch_ref = format!("refs/heads/{branch}");
        let record = self
            .git_worktree_records(&workspace)
            .await?
            .into_iter()
            .find(|record| record.path == path && record.branch_ref.as_deref() == Some(&branch_ref))
            .context("new task worktree is not registered with its Git repository")?;
        let entry = self
            .register_worktree_artifact(
                &state.id,
                &workspace,
                &record,
                WorktreeProvenance::RuntimeCreated,
                None,
                None,
            )
            .await?;
        let generation = entry
            .worktree
            .and_then(|artifact| artifact.generation)
            .context("task worktree has no trusted registration generation")?;
        Ok(super::TaskWorktreeRegistration {
            execution_root_id: entry.execution_root_id,
            generation_token: generation.token,
        })
    }

    async fn register_worktree_artifact(
        &self,
        agent_id: &str,
        workspace: &WorkspaceEntry,
        record: &GitWorktreeRecord,
        provenance: WorktreeProvenance,
        requested_base_ref: Option<&str>,
        resolved_base_commit: Option<&str>,
    ) -> Result<ExecutionRootEntry> {
        let base_execution_root_id = Self::build_execution_root_id(
            &workspace.workspace_id,
            WorkspaceProjectionKind::GitWorktreeRoot,
            &record.path,
        )?;
        let common_dir_text = self
            .git_stdout_at(workspace, &record.path, &["rev-parse", "--git-common-dir"])
            .await?;
        let common_dir = crate::system::workspace::normalize_path(&if Path::new(&common_dir_text)
            .is_absolute()
        {
            PathBuf::from(common_dir_text)
        } else {
            record.path.join(common_dir_text)
        })?;
        let git_dir_text = self
            .git_stdout_at(workspace, &record.path, &["rev-parse", "--git-dir"])
            .await?;
        let git_dir =
            crate::system::workspace::normalize_path(&if Path::new(&git_dir_text).is_absolute() {
                PathBuf::from(git_dir_text)
            } else {
                record.path.join(git_dir_text)
            })?;
        let repository = self.inner.runtime_db.execution_root_entries();
        let active_entries = repository.active_for_workspace(&workspace.workspace_id)?;
        let mut matches = active_entries
            .iter()
            .filter(|entry| entry.filesystem_path == record.path);
        let existing = matches.next().cloned();
        anyhow::ensure!(
            matches.next().is_none(),
            "multiple registrations for linked worktree"
        );
        let generation = match existing.as_ref() {
            Some(existing) => {
                let metadata = existing
                    .worktree
                    .as_ref()
                    .ok_or_else(|| anyhow!("existing worktree registration has no Git identity"))?;
                anyhow::ensure!(
                    metadata.git_dir.as_ref() == Some(&git_dir)
                        && metadata.git_common_dir.as_ref() == Some(&common_dir)
                        && metadata.removal_intent.is_none()
                        && !super::worktree_evidence::has_legacy_removal_intent(metadata),
                    "existing worktree registration changed or has pending removal"
                );
                if metadata.generation.is_some() {
                    super::worktree_evidence::verify_live_generation(workspace, existing)?;
                }
                // Never promote historical metadata to a generation proof
                // just because a worktree presently occupies its path.
                metadata.generation.clone()
            }
            None => Some(super::worktree_evidence::capture_generation(
                &record.path,
                &common_dir,
                &git_dir,
            )?),
        };
        let execution_root_id = existing
            .as_ref()
            .map(|entry| entry.execution_root_id.clone())
            .unwrap_or_else(|| {
                if repository
                    .get(&base_execution_root_id)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    format!("{base_execution_root_id}:{}", crate::ids::runtime_id("gen"))
                } else {
                    base_execution_root_id
                }
            });
        let created_at = existing
            .as_ref()
            .map(|entry| entry.created_at)
            .unwrap_or_else(chrono::Utc::now);
        let previous_worktree = existing.as_ref().and_then(|entry| entry.worktree.as_ref());
        // Refreshing a registration must not fill a missing generation
        // from the observer, including a new incarnation with the same id.
        let (registered_by_agent_id, registered_by_incarnation) = match previous_worktree {
            Some(tree) => (
                tree.registered_by_agent_id.clone(),
                tree.registered_by_incarnation,
            ),
            None => (
                Some(agent_id.to_string()),
                Some(self.instance_incarnation()),
            ),
        };
        let mut authorized_agent_ids = previous_worktree
            .map(|worktree| worktree.authorized_agent_ids.clone())
            .unwrap_or_default();
        if previous_worktree.is_none() && authorized_agent_ids.is_empty() {
            if let Some(owner) = registered_by_agent_id.as_ref() {
                authorized_agent_ids.push(owner.clone());
            }
        }
        let entry = ExecutionRootEntry {
            execution_root_id,
            workspace_id: workspace.workspace_id.clone(),
            filesystem_path: record.path.clone(),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            worktree: Some(WorktreeArtifactMetadata {
                provenance: existing
                    .as_ref()
                    .and_then(|entry| entry.worktree.as_ref())
                    .map(|worktree| worktree.provenance)
                    .unwrap_or(provenance),
                registered_by_agent_id,
                registered_by_incarnation,
                authorized_agent_ids,
                branch: record
                    .branch_ref
                    .as_deref()
                    .and_then(short_branch_name)
                    .map(str::to_owned),
                branch_ref: record.branch_ref.clone(),
                head_commit: record.head.clone(),
                detached: record.detached,
                requested_base_ref: requested_base_ref.map(str::to_owned).or_else(|| {
                    previous_worktree.and_then(|worktree| worktree.requested_base_ref.clone())
                }),
                resolved_base_commit: resolved_base_commit.map(str::to_owned).or_else(|| {
                    previous_worktree.and_then(|worktree| worktree.resolved_base_commit.clone())
                }),
                git_common_dir: Some(common_dir),
                git_dir: Some(git_dir),
                generation,
                removal_intent: None,
                last_cleanup: existing
                    .and_then(|entry| entry.worktree)
                    .and_then(|worktree| worktree.last_cleanup),
                availability: None,
            }),
            created_at,
            removed_at: None,
        };
        repository.upsert(&entry)?;
        self.workspace_state_git_cache()
            .invalidate_workspace(&workspace.workspace_id);
        Ok(entry)
    }

    async fn display_changed_files(
        &self,
        workspace: &WorkspaceEntry,
        worktree_path: &Path,
    ) -> Result<Vec<String>> {
        let status = self
            .run_display_git_stdout_at(
                workspace,
                worktree_path,
                &["status", "--porcelain=v1", "--untracked-files=all"],
            )
            .await?;
        Ok(parse_porcelain_status_paths(&status))
    }

    async fn display_git_worktree_records(
        &self,
        workspace: &WorkspaceEntry,
    ) -> Result<Vec<GitWorktreeRecord>> {
        let text = self
            .run_display_git_stdout_at(
                workspace,
                &workspace.workspace_anchor,
                &["worktree", "list", "--porcelain"],
            )
            .await?;
        parse_git_worktree_records(&text)
    }

    async fn run_display_git_stdout_at(
        &self,
        workspace: &WorkspaceEntry,
        cwd: &Path,
        args: &[&str],
    ) -> Result<String> {
        let mut display_args = Vec::with_capacity(args.len() + 1);
        display_args.push(OsString::from("--no-optional-locks"));
        display_args.extend(args.iter().map(OsString::from));
        let output = self
            .run_git_with_timeout(
                workspace,
                &display_args,
                Some(cwd.to_path_buf()),
                Some(DISPLAY_GIT_COMMAND_TIMEOUT),
            )
            .await?;
        if !output.success {
            return Err(anyhow!("git {} failed: {}", args.join(" "), output.stderr));
        }
        Ok(output.stdout)
    }

    async fn removal_dirty_files(
        &self,
        workspace: &WorkspaceEntry,
        worktree_path: &Path,
    ) -> Result<Vec<String>> {
        let status = self
            .git_stdout_at(
                workspace,
                worktree_path,
                &[
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=all",
                    "--ignored",
                    "--ignore-submodules=none",
                ],
            )
            .await?;
        Ok(parse_porcelain_status_paths(&status))
    }

    async fn git_worktree_records(
        &self,
        workspace: &WorkspaceEntry,
    ) -> Result<Vec<GitWorktreeRecord>> {
        let text = self
            .git_stdout(workspace, &["worktree", "list", "--porcelain"])
            .await?;
        parse_git_worktree_records(&text)
    }

    async fn git_success(&self, workspace: &WorkspaceEntry, args: &[&str]) -> Result<bool> {
        Ok(self
            .run_git(
                workspace,
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
                Some(workspace.workspace_anchor.clone()),
            )
            .await?
            .success)
    }

    async fn git_optional_stdout(
        &self,
        workspace: &WorkspaceEntry,
        args: &[&str],
    ) -> Result<Option<String>> {
        let output = self
            .run_git(
                workspace,
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
                Some(workspace.workspace_anchor.clone()),
            )
            .await?;
        Ok(output.success.then_some(output.stdout))
    }

    async fn git_stdout(&self, workspace: &WorkspaceEntry, args: &[&str]) -> Result<String> {
        self.git_stdout_at(workspace, &workspace.workspace_anchor, args)
            .await
    }

    async fn git_stdout_at(
        &self,
        workspace: &WorkspaceEntry,
        cwd: &Path,
        args: &[&str],
    ) -> Result<String> {
        let output = self
            .run_git(
                workspace,
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
                Some(cwd.to_path_buf()),
            )
            .await?;
        if !output.success {
            return Err(anyhow!("git {} failed: {}", args.join(" "), output.stderr));
        }
        Ok(output.stdout)
    }

    async fn run_git(
        &self,
        workspace: &WorkspaceEntry,
        args: &[OsString],
        cwd: Option<PathBuf>,
    ) -> Result<GitCommandOutput> {
        self.run_git_with_timeout(workspace, args, cwd, None).await
    }

    async fn run_git_with_timeout(
        &self,
        workspace: &WorkspaceEntry,
        args: &[OsString],
        cwd: Option<PathBuf>,
        timeout: Option<std::time::Duration>,
    ) -> Result<GitCommandOutput> {
        let execution_root_id = Self::build_execution_root_id(
            &workspace.workspace_id,
            WorkspaceProjectionKind::CanonicalRoot,
            &workspace.workspace_anchor,
        )?;
        let view = WorkspaceView::new(
            Some(workspace.workspace_id.clone()),
            workspace.workspace_anchor.clone(),
            workspace.workspace_anchor.clone(),
            workspace.workspace_anchor.clone(),
            Some(execution_root_id),
            Some(WorkspaceAccessMode::SharedRead),
            WorkspaceProjectionKind::CanonicalRoot,
            None,
        )?;
        let execution = self
            .effective_execution_for_workspace(ExecutionScopeKind::AgentTurn, view)
            .await?;
        let result = self
            .system()
            .run(
                &execution,
                ProcessRequest {
                    program: ProgramInvocation::Argv {
                        program: "git".into(),
                        args: args.to_vec(),
                    },
                    cwd,
                    env: Vec::new(),
                    env_policy: ProcessEnvPolicy::default(),
                    stdin: StdioSpec::Null,
                    tty: false,
                    capture: CaptureSpec::BOTH,
                    timeout,
                    purpose: ProcessPurpose::InternalGit,
                },
            )
            .await?;
        Ok(GitCommandOutput {
            success: result.exit_status.success(),
            stdout: String::from_utf8_lossy(&result.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&result.stderr).trim().to_string(),
        })
    }
}

pub(crate) fn parse_git_worktree_records(text: &str) -> Result<Vec<GitWorktreeRecord>> {
    let mut records = Vec::new();
    let mut current = GitWorktreeRecord::default();
    for line in text.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if !current.path.as_os_str().is_empty() {
                records.push(current);
                current = GitWorktreeRecord::default();
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            current.path = crate::system::workspace::normalize_path(Path::new(path))?;
        } else if let Some(head) = line.strip_prefix("HEAD ") {
            current.head = Some(head.to_string());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            current.branch_ref = Some(branch.to_string());
        } else if line == "detached" {
            current.detached = true;
        } else if let Some(reason) = line.strip_prefix("locked") {
            current.locked = Some(reason.trim().to_string());
        }
    }
    Ok(records)
}

fn parse_porcelain_status_paths(status: &str) -> Vec<String> {
    let mut files = status
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.get(3..).unwrap_or(line).trim().to_string())
        .collect::<Vec<_>>();
    files.sort();
    files.dedup();
    files
}

fn short_branch_name(branch_ref: &str) -> Option<&str> {
    branch_ref.strip_prefix("refs/heads/")
}

struct UnavailableRootContext<'a> {
    status: &'static str,
    reason: &'a str,
    detail: Option<String>,
    execution_root_id: &'a str,
    execution_root: &'a Path,
    workspace_id: Option<&'a str>,
    repo_path: Option<&'a Path>,
    repo_name: Option<&'a str>,
    branch: Option<&'a str>,
    branch_ref: Option<&'a str>,
    head_commit: Option<&'a str>,
    detached: bool,
}

fn build_unavailable_execution_root_error(context: UnavailableRootContext<'_>) -> anyhow::Error {
    let reason_text = match context.reason {
        "root_removed" => "worktree root was removed",
        "root_present_but_registered_removed" => {
            "worktree root was previously removed and a different directory now exists at its path"
        }
        "directory_missing_lingering_git_record" => {
            "worktree directory is missing while its Git worktree record still exists"
        }
        "directory_missing" => "execution root directory is missing",
        "worktree_moved" => {
            "worktree was moved outside Holon and will not be followed automatically"
        }
        "identity_mismatch" => {
            "worktree path was replaced or no longer matches the registered Git worktree identity"
        }
        "path_not_directory" => "execution root path is not a directory",
        "permission_denied" => "permission denied accessing execution root or repository",
        "mount_or_repository_uncertain" => {
            "repository or mountpoint is unavailable or changed; availability cannot be verified"
        }
        "git_probe_failed" => "Git verification of the execution root failed",
        "removal_pending" => "worktree has an unsettled removal intent",
        "removal_in_progress" => "worktree is currently being removed",
        "cwd_permission_denied" => "permission denied accessing working directory within root",
        "cwd_unavailable" => "working directory within the execution root is missing or unreadable",
        other => other,
    };
    let mut last_known = Vec::new();
    if let Some(repo) = context.repo_path {
        last_known.push(format!("repository={}", repo.display()));
    }
    if let Some(branch) = context.branch {
        last_known.push(format!("branch={branch}"));
    } else if context.detached {
        last_known.push("branch=(detached)".into());
    }
    if let Some(commit) = context.head_commit {
        last_known.push(format!("commit={commit}"));
    }
    let last_known_suffix = if last_known.is_empty() {
        String::new()
    } else {
        format!("; last known {}", last_known.join(", "))
    };
    let detail_suffix = context
        .detail
        .as_deref()
        .map(|detail| format!(" ({detail})"))
        .unwrap_or_default();
    let message = format!(
        "linked worktree root `{}` is {} ({reason_text}{detail_suffix}); project command refused without redirecting to a default directory or agent_home{last_known_suffix}",
        context.execution_root.display(),
        context.status,
    );
    crate::tool::error::ToolError::new("execution_root_unavailable", message)
        .with_domain(crate::runtime_error::RuntimeErrorDomain::Conflict)
        .with_details(serde_json::json!({
            "status": context.status,
            "reason": context.reason,
            "detail": context.detail,
            "execution_root_id": context.execution_root_id,
            "execution_root": context.execution_root.display().to_string(),
            "workspace_id": context.workspace_id,
            "last_known_repository": context.repo_path.map(|path| path.display().to_string()),
            "last_known_repo_name": context.repo_name,
            "last_known_branch": context.branch,
            "last_known_branch_ref": context.branch_ref,
            "last_known_head_commit": context.head_commit,
            "detached": context.detached,
        }))
        .with_recovery_hint(
            "Inspect workspace state with GetWorkspaceState (or `holon workspace status`) and explicitly select, detach, or create a verified target with SwitchWorkspace, DetachWorkspace, or CreateWorktree; ask the operator if the original branch conflicts or was removed.",
        )
        .with_retryable(false)
        .into()
}

fn path_targets_root(candidate: &Path, root: &Path) -> bool {
    let candidate = normalize_absolute_path(candidate);
    let root = normalize_absolute_path(root);
    candidate.starts_with(&root)
}

fn normalize_absolute_path(path: &std::path::Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

fn sanitize_label(label: &str) -> String {
    let mut value = label
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    while value.contains("--") {
        value = value.replace("--", "-");
    }
    let value = value.trim_matches('-');
    if value.is_empty() {
        "worktree".into()
    } else {
        value.chars().take(64).collect()
    }
}

fn update_cleanup_evidence(
    entry: &mut ExecutionRootEntry,
    status: &str,
    changed_files: Vec<String>,
    error: Option<String>,
) {
    if let Some(worktree) = entry.worktree.as_mut() {
        worktree.last_cleanup = Some(WorktreeCleanupEvidence {
            status: status.to_string(),
            changed_files,
            error,
            inspected_at: chrono::Utc::now(),
        });
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
