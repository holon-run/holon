//! One cleanup policy, with explicit runtime and frozen Host execution adapters.
use super::*;
use crate::host_registry::WorkspaceCleanupLeaseGuard;
use crate::runtime_db::repositories::WorktreeCleanupTask;
use crate::runtime_db::task_snapshot::TaskDomainLoadRequest;
use crate::system::ProcessEnvPolicy;
use crate::system::{EffectiveExecution, LocalSystem};
use crate::types::{ExecutionRootEntry, WorktreeProvenance};

pub(crate) struct FrozenWorktreeCleanup<'a> {
    system: LocalSystem,
    execution: EffectiveExecution,
    registry: Option<CleanupRegistry>,
    reserved_lease: Option<&'a WorkspaceCleanupLeaseGuard>,
    finishing_task: Option<WorktreeCleanupTask<'a>>,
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
        crate::runtime_db::repositories::original_task_deletion_fenced_on(
            tx,
            runtime.inner.mutation_owner.agent_id(),
            task_id,
        )
    })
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

impl<'a> FrozenWorktreeCleanup<'a> {
    pub(crate) fn new(execution: EffectiveExecution, _repo_root: PathBuf) -> Result<Self> {
        Ok(Self {
            system: LocalSystem::new(),
            execution,
            registry: None,
            reserved_lease: None,
            finishing_task: None,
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
    pub(crate) fn with_finishing_task(mut self, task: WorktreeCleanupTask<'a>) -> Self {
        self.finishing_task = Some(task);
        self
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
                    env_policy: ProcessEnvPolicy::default(),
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
    mut frozen: FrozenWorktreeCleanup<'_>,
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
        None,
    )
    .await
}

pub(in crate::runtime) async fn cleanup_fenced_original_control_metadata(
    runtime: &RuntimeHandle,
    origin: PathBuf,
    task_id: &str,
    metadata: &mut serde_json::Value,
    lease: &WorkspaceCleanupLeaseGuard,
) -> Result<ObservedOriginalControlCleanup> {
    observe_original_control_cleanup(
        runtime,
        origin,
        task_id,
        metadata,
        "terminal_task_result",
        Some(lease),
    )
    .await
}

async fn observe_original_control_cleanup(
    runtime: &RuntimeHandle,
    origin: PathBuf,
    task_id: &str,
    metadata: &mut serde_json::Value,
    reason: &str,
    reserved_lease: Option<&WorkspaceCleanupLeaseGuard>,
) -> Result<ObservedOriginalControlCleanup> {
    let execution = runtime
        .effective_execution(ExecutionScopeKind::AgentTurn)
        .await?;
    let mut frozen = FrozenWorktreeCleanup::new(execution, origin)?.with_registry(
        runtime.inner.runtime_db.clone(),
        runtime.inner.host_bridge.clone(),
    );
    if reason == "terminal_task_result" {
        frozen = frozen.with_finishing_task(WorktreeCleanupTask::Completion {
            task_id,
            owner: runtime.inner.mutation_owner.agent_id(),
        });
    }
    frozen.reserved_lease = reserved_lease;
    frozen.require_merged_branch = reserved_lease.is_some();
    let cleanup = cleanup_metadata(&mut frozen, task_id, metadata, reason).await?;
    Ok(ObservedOriginalControlCleanup {
        cleanup,
        audits: frozen.audits,
    })
}
#[cfg(test)]
pub(crate) async fn cleanup_completion_worktree_for_test(
    mut frozen: FrozenWorktreeCleanup<'_>,
    task_id: &str,
    metadata: &mut serde_json::Value,
) -> Result<(TaskOwnedWorktreeCleanupStatus, Vec<AuditEvent>)> {
    let result = cleanup_metadata(&mut frozen, task_id, metadata, "agent_lifecycle_stop").await?;
    Ok((result.status, frozen.audits))
}

impl FrozenWorktreeCleanup<'_> {
    async fn acquire_lease(
        &self,
        registry: &CleanupRegistry,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
    ) -> Result<Option<WorkspaceCleanupLeaseGuard>> {
        let execution_root_id = &root.execution_root_id;
        if let Some(lease) = self.reserved_lease {
            anyhow::ensure!(
                lease.execution_root_id() == execution_root_id,
                "reserved cleanup lease belongs to a different execution root"
            );
            return Ok(None);
        }
        let target = crate::host_registry::CheckoutFenceTarget::from_root_entry(root);
        if let Some(WorktreeCleanupTask::OriginalStop { record, exit }) = self.finishing_task {
            use crate::runtime::worktree_evidence as evidence;
            if evidence::path_is_absent(root)? {
                evidence::require_double_absent(workspace, root)?;
            } else {
                evidence::verify_live_generation(workspace, root)?;
            }
            let host = registry
                .host
                .as_ref()
                .context("missing original Stop host")?;
            let lease = host.reserve_real_reference_cleanup_lease(&target, |live_executions| {
                registry
                    .db
                    .execution_root_entries()
                    .handoff_original_stop_real_references(root, record, exit, live_executions)
            })?;
            return Ok(Some(lease));
        }
        let allowance = self.finishing_task.map_or(
            crate::runtime::workspace::WorktreeCleanupAllowance::None,
            |task| task.real_reference_allowance(root, None),
        );
        match registry.host.as_ref() {
            Some(host) => Ok(Some(host.reserve_real_reference_cleanup_lease(
                &target,
                |live_executions| {
                    registry
                        .db
                        .execution_root_entries()
                        .check_worktree_real_references(root, live_executions, allowance)
                },
            )?)),
            None => {
                registry
                    .db
                    .execution_root_entries()
                    .check_worktree_real_references(root, &[], allowance)?;
                Ok(None)
            }
        }
    }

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
        artifact: &TaskOwnedWorktreeArtifact,
    ) -> Result<TaskOwnedWorktreeRemoveOutcome> {
        let (registry, workspace, root) = self.registered_root(artifact)?;
        let db = registry.db.clone();
        let host = registry.host.clone();
        let _lease = self.acquire_lease(registry, &workspace, &root).await?;
        let live_executions = host
            .as_ref()
            .map(|host| host.live_execution_observations())
            .transpose()?
            .unwrap_or_default();
        let intent =
            crate::runtime::worktree_evidence::prepare_physical_removal_with_task_real_references(
                &db,
                &workspace,
                &root,
                false,
                self.finishing_task,
                &live_executions,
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
        let live_executions = host
            .as_ref()
            .map(|host| host.live_execution_observations())
            .transpose()?
            .unwrap_or_default();
        crate::runtime::worktree_evidence::archive_absent_with_task_real_references(
            &db,
            &workspace,
            &intent,
            self.finishing_task,
            &live_executions,
        )?;
        if let Some(cache) = host.as_ref().and_then(|h| h.workspace_state_git_cache()) {
            cache.invalidate_workspace(&workspace.workspace_id);
        }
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
                    env_policy: ProcessEnvPolicy::default(),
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
    fn live_executions(
        &self,
    ) -> Result<Vec<crate::runtime::workspace::WorkspaceExecutionObservation>> {
        match self.host.as_ref() {
            Some(host) => host.live_execution_observations(),
            None => Ok(Vec::new()),
        }
    }
}

async fn cleanup_metadata(
    adapter: &mut FrozenWorktreeCleanup<'_>,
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
            let _lease = adapter.acquire_lease(registry, &workspace, &root).await?;
            let live_executions = registry.live_executions()?;
            evidence::archive_absent_with_task_real_references(
                &registry.db,
                &workspace,
                &root,
                adapter.finishing_task,
                &live_executions,
            )?;
            if let Some(cache) = registry
                .host
                .as_ref()
                .and_then(|h| h.workspace_state_git_cache())
            {
                cache.invalidate_workspace(&workspace.workspace_id);
            }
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

    match adapter.remove(&artifact).await {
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
