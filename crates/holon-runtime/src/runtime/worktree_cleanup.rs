//! One cleanup policy, with explicit runtime and frozen Host execution adapters.
use super::*;
use crate::host_registry::WorkspaceCleanupLeaseGuard;
use crate::runtime_db::task_snapshot::TaskDomainLoadRequest;
use crate::system::{EffectiveExecution, LocalSystem};
use crate::types::{ExecutionRootEntry, WorktreeProvenance};

pub(crate) struct FrozenWorktreeCleanup {
    system: LocalSystem,
    execution: EffectiveExecution,
    registry: Option<CleanupRegistry>,
    finishing_task_owner: Option<String>,
    audits: Vec<AuditEvent>,
    require_merged_branch: bool,
}

struct CleanupRegistry {
    db: crate::runtime_db::RuntimeDb,
    host: Option<crate::host::RuntimeHostBridge>,
}
pub(in crate::runtime) struct ObservedOriginalControlCleanup {
    pub(in crate::runtime) cleanup: TaskOwnedWorktreeCleanup,
    pub(in crate::runtime) audits: Vec<AuditEvent>,
}
pub(crate) struct ObservedWorktreeCleanup {
    pub(crate) status: TaskOwnedWorktreeCleanupStatus,
    pub(crate) audits: Vec<AuditEvent>,
}

pub(in crate::runtime) fn original_task_deletion_fenced(
    runtime: &RuntimeHandle,
    task_id: &str,
) -> Result<bool> {
    runtime.inner.runtime_db.transaction(|tx| {
        original_task_deletion_fenced_on(tx, runtime.inner.mutation_owner.agent_id(), task_id)
    })
}

pub(in crate::runtime) fn original_task_deletion_fenced_on(
    connection: &rusqlite::Connection,
    agent_id: &str,
    task_id: &str,
) -> Result<bool> {
    use rusqlite::OptionalExtension;
    let raw: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id=?1 AND owner_agent_id=?2",
            rusqlite::params![task_id, agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(false);
    };
    let task = crate::runtime_db::repositories::decode_task_payload(&raw)?;
    anyhow::ensure!(
        task.id == task_id && task.agent_id == agent_id,
        "worktree deletion Task projection mismatch"
    );
    if task.detail.as_ref().is_some_and(|detail| {
        detail["worktree"]["cleanup_reason"].as_str() == Some("agent_deleted")
    }) {
        return Ok(true);
    }
    let Some(target) = task.target() else {
        return Ok(false);
    };
    crate::runtime_db::repositories::task_target_is_deleted(connection, &target)
}

pub(super) fn retain_deleted_target_metadata(
    task_id: &str,
    worktree: &mut serde_json::Value,
) -> Result<(TaskOwnedWorktreeCleanup, AuditEvent)> {
    anyhow::ensure!(worktree.is_object(), "invalid task-owned worktree metadata");
    worktree["cleanup_status"] =
        serde_json::json!(TaskOwnedWorktreeCleanupStatus::Retained.label());
    worktree["cleanup_reason"] = serde_json::json!("agent_deleted");
    worktree["retained_for_review"] = serde_json::json!(true);
    worktree["cleanup_owner_task_id"] = serde_json::json!(task_id);
    worktree["auto_cleaned_up"] = serde_json::json!(false);
    Ok((
        TaskOwnedWorktreeCleanup {
            changed_files: changed_files_from_metadata(worktree),
            status: TaskOwnedWorktreeCleanupStatus::Retained,
        },
        AuditEvent::legacy(
            "task_worktree_cleanup_retained",
            serde_json::json!({
                "task_id": task_id,
                "worktree": worktree,
                "reason": "agent_deleted",
            }),
        ),
    ))
}

impl FrozenWorktreeCleanup {
    pub(crate) fn new(execution: EffectiveExecution, _repo_root: PathBuf) -> Result<Self> {
        Ok(Self {
            system: LocalSystem::new(),
            execution,
            registry: None,
            finishing_task_owner: None,
            audits: Vec::new(),
            require_merged_branch: false,
        })
    }

    pub(crate) fn with_registry(
        mut self,
        db: crate::runtime_db::RuntimeDb,
        host: Option<crate::host::RuntimeHostBridge>,
    ) -> Self {
        self.registry = Some(CleanupRegistry { db, host });
        self
    }

    // Called only after the control path proved that the original producer
    // exited. Its pending status publication isn't a separate live consumer.
    pub(crate) fn with_finishing_task_owner(mut self, owner: String) -> Self {
        self.finishing_task_owner = Some(owner);
        self
    }

    fn finishing_task(&self, task_id: &str) -> Option<(String, String)> {
        self.finishing_task_owner
            .as_ref()
            .map(|owner| (task_id.to_owned(), owner.clone()))
    }

    fn registered_root(
        &self,
        artifact: &TaskOwnedWorktreeArtifact,
    ) -> Result<(&CleanupRegistry, WorkspaceEntry, ExecutionRootEntry)> {
        let registry = self
            .registry
            .as_ref()
            .context("missing worktree registry")?;
        let registration = artifact
            .registration
            .as_ref()
            .context("task worktree has no trusted registration")?;
        let root = registry
            .db
            .execution_root_entries()
            .get(&registration.execution_root_id)?
            .context("task worktree registration was not found")?;
        let metadata = root
            .worktree
            .as_ref()
            .context("missing task worktree Git metadata")?;
        anyhow::ensure!(
            metadata.provenance == WorktreeProvenance::RuntimeCreated
                && root.filesystem_path == artifact.worktree_path
                && metadata.branch.as_deref() == Some(&artifact.worktree_branch)
                && metadata
                    .generation
                    .as_ref()
                    .is_some_and(|generation| generation.token == registration.generation_token),
            "task worktree does not match the registered Git generation"
        );
        let workspace = registry
            .db
            .workspace_entries()
            .get(&root.workspace_id)?
            .context("missing registered task workspace")?;
        Ok((registry, workspace, root))
    }
    async fn git(
        &mut self,
        cwd: &Path,
        args: &[&str],
        context: &str,
        purpose: ProcessPurpose,
    ) -> Result<String> {
        let output = self
            .system
            .run(
                &self.execution,
                ProcessRequest {
                    program: ProgramInvocation::Argv {
                        program: "git".into(),
                        args: args.iter().map(OsString::from).collect(),
                    },
                    cwd: Some(cwd.to_path_buf()),
                    env: vec![],
                    stdin: StdioSpec::Null,
                    tty: false,
                    capture: CaptureSpec::BOTH,
                    timeout: None,
                    purpose,
                },
            )
            .await
            .with_context(|| context.to_owned())?;
        if !output.exit_status.success() {
            anyhow::bail!(
                "{context}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}
pub(crate) async fn cleanup_frozen_worktree(
    mut frozen: FrozenWorktreeCleanup,
    task_id: &str,
    metadata: &mut serde_json::Value,
    reason: &str,
) -> Result<ObservedWorktreeCleanup> {
    let result = cleanup_metadata(&mut frozen, task_id, metadata, reason).await?;
    Ok(ObservedWorktreeCleanup {
        status: result.status,
        audits: frozen.audits,
    })
}
/// Reuse the same cleanup policy/Git adapter; keep its historical audit behavior intact.
pub(super) async fn cleanup_original_control_metadata(
    runtime: &RuntimeHandle,
    task_id: &str,
    metadata: &mut serde_json::Value,
    reason: &str,
) -> Result<ObservedOriginalControlCleanup> {
    observe_original_control_cleanup(
        runtime,
        runtime.workspace_root(),
        task_id,
        metadata,
        reason,
        false,
    )
    .await
}

pub(in crate::runtime) async fn cleanup_fenced_original_control_metadata(
    runtime: &RuntimeHandle,
    origin: PathBuf,
    task_id: &str,
    metadata: &mut serde_json::Value,
) -> Result<ObservedOriginalControlCleanup> {
    observe_original_control_cleanup(
        runtime,
        origin,
        task_id,
        metadata,
        "terminal_task_result",
        true,
    )
    .await
}

async fn observe_original_control_cleanup(
    runtime: &RuntimeHandle,
    origin: PathBuf,
    task_id: &str,
    metadata: &mut serde_json::Value,
    reason: &str,
    require_merged_branch: bool,
) -> Result<ObservedOriginalControlCleanup> {
    let execution = runtime
        .effective_execution(ExecutionScopeKind::AgentTurn)
        .await?;
    let mut frozen = FrozenWorktreeCleanup::new(execution, origin)?.with_registry(
        runtime.inner.runtime_db.clone(),
        runtime.inner.host_bridge.clone(),
    );
    if reason == "terminal_task_result" {
        frozen =
            frozen.with_finishing_task_owner(runtime.inner.mutation_owner.agent_id().to_owned());
    }
    frozen.require_merged_branch = require_merged_branch;
    let cleanup = cleanup_metadata(&mut frozen, task_id, metadata, reason).await?;
    Ok(ObservedOriginalControlCleanup {
        cleanup,
        audits: frozen.audits,
    })
}
#[cfg(test)]
pub(crate) async fn cleanup_completion_worktree_for_test(
    mut frozen: FrozenWorktreeCleanup,
    task_id: &str,
    metadata: &mut serde_json::Value,
) -> Result<(TaskOwnedWorktreeCleanupStatus, Vec<AuditEvent>)> {
    let result = cleanup_metadata(&mut frozen, task_id, metadata, "agent_lifecycle_stop").await?;
    Ok((result.status, frozen.audits))
}

impl FrozenWorktreeCleanup {
    fn audit(&mut self, event: &AuditEvent) -> Result<()> {
        self.audits.push(event.clone());
        Ok(())
    }
    async fn current_branch(&mut self, path: &Path) -> Result<String> {
        self.git(
            path,
            &["rev-parse", "--abbrev-ref", "HEAD"],
            "failed to inspect worktree branch",
            ProcessPurpose::InternalGit,
        )
        .await
    }
    async fn changed_files(&mut self, path: &Path) -> Result<Vec<String>> {
        let status = self
            .git(
                path,
                &["status", "--porcelain"],
                "failed to inspect worktree status",
                ProcessPurpose::InternalGit,
            )
            .await?;
        let mut paths = status
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let trimmed = line.trim();
                trimmed
                    .get(3..)
                    .filter(|path| !path.trim().is_empty())
                    .unwrap_or(trimmed)
                    .to_owned()
            })
            .collect::<Vec<_>>();
        paths.sort();
        Ok(paths)
    }
    async fn remove(
        &mut self,
        task_id: &str,
        artifact: &TaskOwnedWorktreeArtifact,
    ) -> Result<TaskOwnedWorktreeRemoveOutcome> {
        let (registry, workspace, root) = self.registered_root(artifact)?;
        let db = registry.db.clone();
        let _lease = registry.acquire_lease(&root.execution_root_id).await?;
        let finishing_task = self.finishing_task(task_id);
        let finishing_task = finishing_task
            .as_ref()
            .map(|(task, owner)| (task.as_str(), owner.as_str()));
        let intent = crate::runtime::worktree_evidence::prepare_physical_removal_with_task(
            &db,
            &workspace,
            &root,
            false,
            finishing_task,
        )?;
        let repo = workspace.workspace_anchor.clone();
        let path = artifact
            .worktree_path
            .to_str()
            .context("worktree path is not UTF-8")?;
        self.git(
            &repo,
            &["worktree", "remove", path],
            "git worktree remove failed",
            ProcessPurpose::WorktreeSetup,
        )
        .await?;
        crate::runtime::worktree_evidence::archive_absent_with_task(
            &db,
            &workspace,
            &intent,
            finishing_task,
        )?;
        let branch_ref = format!("refs/heads/{}", artifact.worktree_branch);
        let output = match self
            .system
            .run(
                &self.execution,
                ProcessRequest {
                    program: ProgramInvocation::Argv {
                        program: "git".into(),
                        args: ["show-ref", "--verify", "--quiet", &branch_ref]
                            .into_iter()
                            .map(OsString::from)
                            .collect(),
                    },
                    cwd: Some(repo.clone()),
                    env: vec![],
                    stdin: StdioSpec::Null,
                    tty: false,
                    capture: CaptureSpec::BOTH,
                    timeout: None,
                    purpose: ProcessPurpose::InternalGit,
                },
            )
            .await
        {
            Ok(output) => output,
            Err(error) => {
                return Ok(TaskOwnedWorktreeRemoveOutcome {
                    branch_deleted: false,
                    branch_delete_error: Some(format!(
                        "failed to inspect worktree branch ref: {error:#}"
                    )),
                });
            }
        };
        if !output.exit_status.success() {
            return Ok(TaskOwnedWorktreeRemoveOutcome {
                branch_deleted: false,
                branch_delete_error: (output.exit_status.code() != Some(1)).then(|| {
                    format!(
                        "failed to inspect worktree branch ref ({}): {}",
                        output.exit_status,
                        String::from_utf8_lossy(&output.stderr).trim(),
                    )
                }),
            });
        }
        let delete_flag = if self.require_merged_branch {
            "-d"
        } else {
            "-D"
        };
        match self
            .git(
                &repo,
                &["branch", delete_flag, "--", &artifact.worktree_branch],
                "git branch deletion failed",
                ProcessPurpose::InternalGit,
            )
            .await
        {
            Ok(_) => Ok(TaskOwnedWorktreeRemoveOutcome {
                branch_deleted: true,
                branch_delete_error: None,
            }),
            Err(error) => Ok(TaskOwnedWorktreeRemoveOutcome {
                branch_deleted: false,
                branch_delete_error: Some(error.to_string()),
            }),
        }
    }
}

impl CleanupRegistry {
    async fn acquire_lease(
        &self,
        execution_root_id: &str,
    ) -> Result<Option<WorkspaceCleanupLeaseGuard>> {
        match self.host.as_ref() {
            Some(host) => Ok(Some(
                host.acquire_workspace_cleanup_lease(execution_root_id)
                    .await?,
            )),
            None => Ok(None),
        }
    }
}

async fn cleanup_metadata(
    adapter: &mut FrozenWorktreeCleanup,
    task_id: &str,
    worktree: &mut serde_json::Value,
    reason: &str,
) -> Result<TaskOwnedWorktreeCleanup> {
    // Only deletion evidence overrides the normal clean/dirty cleanup policy.
    if reason == "agent_deleted" || worktree["cleanup_reason"].as_str() == Some("agent_deleted") {
        let (cleanup, audit) = retain_deleted_target_metadata(task_id, worktree)?;
        adapter.audit(&audit)?;
        return Ok(cleanup);
    }
    let artifact = match parse_task_owned_worktree_artifact(worktree) {
        Ok(artifact) => artifact,
        Err(err) => {
            let error = err.to_string();
            worktree["cleanup_status"] =
                serde_json::json!(TaskOwnedWorktreeCleanupStatus::Failed.label());
            worktree["cleanup_error"] = serde_json::json!(error);
            adapter.audit(&AuditEvent::legacy(
                "task_worktree_cleanup_failed",
                serde_json::json!({
                    "task_id": task_id,
                    "reason": reason,
                    "error": worktree["cleanup_error"],
                }),
            ))?;
            return Ok(TaskOwnedWorktreeCleanup {
                changed_files: Vec::new(),
                status: TaskOwnedWorktreeCleanupStatus::Failed,
            });
        }
    };

    let preflight = async {
        use crate::runtime::worktree_evidence as evidence;
        let (registry, workspace, root) = adapter.registered_root(&artifact)?;
        if root.removed_at.is_some() {
            return Ok(true);
        }
        if evidence::path_is_absent(&root)? {
            let _lease = registry.acquire_lease(&root.execution_root_id).await?;
            let finishing_task = adapter
                .finishing_task_owner
                .as_deref()
                .map(|owner| (task_id, owner));
            evidence::archive_absent_with_task(&registry.db, &workspace, &root, finishing_task)?;
            return Ok::<_, anyhow::Error>(true);
        }
        evidence::verify_live_generation(&workspace, &root)?;
        Ok(false)
    }
    .await;
    let already_removed = match preflight {
        Ok(already_removed) => already_removed,
        Err(error) => {
            worktree["cleanup_status"] =
                serde_json::json!(TaskOwnedWorktreeCleanupStatus::Retained.label());
            worktree["cleanup_reason"] = serde_json::json!("registration_not_safe_to_remove");
            worktree["cleanup_error"] = serde_json::json!(error.to_string());
            adapter.audit(&AuditEvent::legacy(
                "task_worktree_cleanup_retained",
                serde_json::json!({
                    "task_id": task_id, "cleanup_trigger": reason,
                    "reason": worktree["cleanup_reason"], "error": worktree["cleanup_error"],
                }),
            ))?;
            return Ok(TaskOwnedWorktreeCleanup {
                changed_files: changed_files_from_metadata(worktree),
                status: TaskOwnedWorktreeCleanupStatus::Retained,
            });
        }
    };

    if already_removed {
        worktree["cleanup_status"] =
            serde_json::json!(TaskOwnedWorktreeCleanupStatus::AlreadyRemoved.label());
        worktree["cleanup_reason"] = serde_json::json!("registration_already_retired");
        worktree["auto_cleaned_up"] = serde_json::json!(true);
        adapter.audit(&AuditEvent::legacy(
            "task_worktree_cleanup_already_removed",
            serde_json::json!({
                "task_id": task_id,
                "worktree_path": artifact.worktree_path,
                "worktree_branch": artifact.worktree_branch,
                "reason": reason,
            }),
        ))?;
        return Ok(TaskOwnedWorktreeCleanup {
            changed_files: Vec::new(),
            status: TaskOwnedWorktreeCleanupStatus::AlreadyRemoved,
        });
    }

    let actual_branch = adapter.current_branch(&artifact.worktree_path).await;
    match actual_branch {
        Ok(actual_branch) if actual_branch != artifact.worktree_branch => {
            worktree["cleanup_status"] =
                serde_json::json!(TaskOwnedWorktreeCleanupStatus::Retained.label());
            worktree["cleanup_reason"] = serde_json::json!("branch_mismatch");
            worktree["actual_branch"] = serde_json::json!(actual_branch);
            adapter.audit(&AuditEvent::legacy(
                "task_worktree_cleanup_retained",
                serde_json::json!({
                    "task_id": task_id,
                    "worktree_path": artifact.worktree_path,
                    "worktree_branch": artifact.worktree_branch,
                    "actual_branch": actual_branch,
                    "reason": "branch_mismatch",
                    "cleanup_trigger": reason,
                }),
            ))?;
            return Ok(TaskOwnedWorktreeCleanup {
                changed_files: changed_files_from_metadata(worktree),
                status: TaskOwnedWorktreeCleanupStatus::Retained,
            });
        }
        Err(err) => {
            let error = err.to_string();
            worktree["cleanup_status"] =
                serde_json::json!(TaskOwnedWorktreeCleanupStatus::Retained.label());
            worktree["cleanup_reason"] = serde_json::json!("branch_inspection_failed");
            worktree["cleanup_error"] = serde_json::json!(error);
            adapter.audit(&AuditEvent::legacy(
                "task_worktree_cleanup_retained",
                serde_json::json!({
                    "task_id": task_id,
                    "worktree_path": artifact.worktree_path,
                    "worktree_branch": artifact.worktree_branch,
                    "reason": "branch_inspection_failed",
                    "cleanup_trigger": reason,
                    "error": worktree["cleanup_error"],
                }),
            ))?;
            return Ok(TaskOwnedWorktreeCleanup {
                changed_files: changed_files_from_metadata(worktree),
                status: TaskOwnedWorktreeCleanupStatus::Retained,
            });
        }
        _ => {}
    }

    let changed_files = match adapter.changed_files(&artifact.worktree_path).await {
        Ok(changed_files) => changed_files,
        Err(err) => {
            let error = err.to_string();
            worktree["cleanup_status"] =
                serde_json::json!(TaskOwnedWorktreeCleanupStatus::Retained.label());
            worktree["cleanup_reason"] = serde_json::json!("change_detection_failed");
            worktree["cleanup_error"] = serde_json::json!(error);
            adapter.audit(&AuditEvent::legacy(
                "task_worktree_cleanup_retained",
                serde_json::json!({
                    "task_id": task_id,
                    "worktree_path": artifact.worktree_path,
                    "worktree_branch": artifact.worktree_branch,
                    "reason": "change_detection_failed",
                    "cleanup_trigger": reason,
                    "error": worktree["cleanup_error"],
                }),
            ))?;
            return Ok(TaskOwnedWorktreeCleanup {
                changed_files: changed_files_from_metadata(worktree),
                status: TaskOwnedWorktreeCleanupStatus::Retained,
            });
        }
    };
    worktree["changed_files"] = serde_json::json!(changed_files);

    if !changed_files.is_empty() {
        worktree["cleanup_status"] =
            serde_json::json!(TaskOwnedWorktreeCleanupStatus::Retained.label());
        worktree["cleanup_reason"] = serde_json::json!("changed_files");
        worktree["retained_for_review"] = serde_json::json!(true);
        adapter.audit(&AuditEvent::legacy(
            "worktree_retained_for_review",
            serde_json::json!({
                "task_id": task_id,
                "worktree_path": artifact.worktree_path,
                "worktree_branch": artifact.worktree_branch,
                "changed_files": changed_files,
                "reason": "changes detected in worktree",
                "cleanup_trigger": reason,
            }),
        ))?;
        return Ok(TaskOwnedWorktreeCleanup {
            changed_files,
            status: TaskOwnedWorktreeCleanupStatus::Retained,
        });
    }

    match adapter.remove(task_id, &artifact).await {
        Ok(remove_outcome) => {
            worktree["cleanup_status"] =
                serde_json::json!(TaskOwnedWorktreeCleanupStatus::Cleaned.label());
            worktree["cleanup_reason"] = serde_json::json!("clean_worktree");
            worktree["auto_cleaned_up"] = serde_json::json!(true);
            worktree["branch_cleanup_status"] =
                serde_json::json!(if remove_outcome.branch_deleted {
                    "deleted"
                } else if remove_outcome.branch_delete_error.is_some() {
                    "retained"
                } else {
                    "already_removed"
                });
            if let Some(error) = remove_outcome.branch_delete_error.as_ref() {
                worktree["branch_cleanup_error"] = serde_json::json!(error);
                adapter.audit(&AuditEvent::legacy(
                    "task_worktree_branch_cleanup_retained",
                    serde_json::json!({
                        "task_id": task_id,
                        "worktree_path": artifact.worktree_path,
                        "worktree_branch": artifact.worktree_branch,
                        "reason": reason,
                        "error": error,
                    }),
                ))?;
            }
            adapter.audit(&AuditEvent::legacy(
                "worktree_auto_cleaned_up",
                serde_json::json!({
                    "task_id": task_id,
                    "worktree_path": artifact.worktree_path,
                    "worktree_branch": artifact.worktree_branch,
                    "reason": reason,
                    "branch_cleanup_status": worktree["branch_cleanup_status"],
                }),
            ))?;
            Ok(TaskOwnedWorktreeCleanup {
                changed_files,
                status: TaskOwnedWorktreeCleanupStatus::Cleaned,
            })
        }
        Err(err) => {
            let error = err.to_string();
            worktree["auto_cleaned_up"] = serde_json::json!(false);
            worktree["cleanup_status"] =
                serde_json::json!(TaskOwnedWorktreeCleanupStatus::Failed.label());
            worktree["cleanup_error"] = serde_json::json!(error);
            adapter.audit(&AuditEvent::legacy(
                "worktree_auto_cleanup_failed",
                serde_json::json!({
                    "task_id": task_id,
                    "worktree_path": artifact.worktree_path,
                    "worktree_branch": artifact.worktree_branch,
                    "reason": reason,
                    "error": worktree["cleanup_error"],
                }),
            ))?;
            Ok(TaskOwnedWorktreeCleanup {
                changed_files,
                status: TaskOwnedWorktreeCleanupStatus::Failed,
            })
        }
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "worktree_cleanup_tests.rs"]
mod tests;
