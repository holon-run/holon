//! Terminal settlement for task-owned, one-shot worktrees.
use super::child_task_terminal::OriginalChildTaskProducer;
use super::task_worktree_settlement_lock::lock_task_worktree_settlement;
use super::worktree::cleanup::{
    cleanup_fenced_original_control_metadata, original_task_deletion_fenced,
    ObservedOriginalControlCleanup,
};
use super::worktree::{
    TaskOwnedWorktreeCleanup, TaskOwnedWorktreeCleanupStatus, TaskWorktreeGeneration,
    VerifiedTaskWorktree,
};
use super::*;
use crate::host_registry::WorkspaceCleanupLeaseGuard;
use crate::runtime_db::repositories::WorktreeCleanupTask;
use crate::runtime_db::task_worktree_settlement::{
    TaskWorktreeIntentWrite, TaskWorktreeSettlementBinding,
};
use crate::types::ExecutionRootEntry;

#[derive(serde::Serialize, serde::Deserialize)]
struct Decision {
    metadata: serde_json::Value,
    changed_files: Vec<String>,
    audits: Vec<AuditEvent>,
}

impl Decision {
    fn retain(mut metadata: serde_json::Value, task_id: &str, reason: &str) -> Self {
        metadata["cleanup_status"] = serde_json::json!("retained");
        metadata["cleanup_reason"] = serde_json::json!(reason);
        metadata["auto_cleaned_up"] = serde_json::json!(false);
        let changed_files = metadata["changed_files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|path| path.as_str().map(ToOwned::to_owned))
            .collect();
        let audits = vec![AuditEvent::legacy(
            "task_worktree_cleanup_retained",
            serde_json::json!({
                "task_id": task_id,
                "worktree_path": metadata["worktree_path"],
                "worktree_branch": metadata["worktree_branch"],
                "reason": reason,
            }),
        )];
        Self {
            metadata,
            changed_files,
            audits,
        }
    }

    fn install(self, metadata: &mut serde_json::Value) -> Result<ObservedOriginalControlCleanup> {
        let status = match self.metadata["cleanup_status"].as_str() {
            Some("cleaned") => TaskOwnedWorktreeCleanupStatus::Cleaned,
            Some("already_removed") => TaskOwnedWorktreeCleanupStatus::AlreadyRemoved,
            Some("retained") => TaskOwnedWorktreeCleanupStatus::Retained,
            Some("failed") => TaskOwnedWorktreeCleanupStatus::Failed,
            _ => anyhow::bail!("unexpected persisted task worktree cleanup decision"),
        };
        *metadata = self.metadata;
        Ok(ObservedOriginalControlCleanup {
            cleanup: TaskOwnedWorktreeCleanup {
                changed_files: self.changed_files,
                status,
            },
            audits: self.audits,
        })
    }
}

impl RuntimeHandle {
    pub(super) async fn settle_original_task_worktree(
        &self,
        source: &OriginalChildTaskProducer,
        task_id: &str,
        detail: &mut serde_json::Value,
    ) -> Result<Option<ObservedOriginalControlCleanup>> {
        let Some(metadata) = detail.get_mut("worktree").filter(|value| value.is_object()) else {
            return Ok(None);
        };
        // This is the monitor's original, sealed Child target, not a child
        // selected by a path or a string in terminal metadata.
        let generation = {
            let view = source.source_view()?;
            serde_json::from_value::<TaskWorktreeGeneration>(metadata["generation"].clone())
                .ok()
                .filter(|generation| {
                    generation.parent_task_id == task_id
                        && view.target().is_some_and(|target| {
                            target.has_created_child_duty()
                                && target.target_scope().is_some_and(|scope| {
                                    scope.agent_id == generation.child_id
                                        && scope.identity_incarnation
                                            == generation.child_incarnation
                                })
                        })
                })
        };
        let Some(generation) = generation else {
            return Decision::retain(metadata.clone(), task_id, "worktree_generation_unproven")
                .install(metadata)
                .map(Some);
        };
        let scope = &source.address().scope;
        let binding = TaskWorktreeSettlementBinding {
            parent_id: scope.agent_id.clone(),
            parent_incarnation: scope.identity_incarnation,
            task_id: task_id.to_owned(),
            child_id: generation.child_id.clone(),
            child_incarnation: generation.child_incarnation,
            execution_root_id: generation.execution_root_id.clone(),
            nonce: generation.nonce,
        };
        // A cancelled observer may retry, but must not drop the settlement lock
        // while the first observer is still changing Git or recording its outcome.
        let runtime = self.clone();
        let original = metadata.clone();
        let decision = tokio::spawn(async move {
            runtime
                .decide_task_worktree_settlement(&binding, &generation, original)
                .await
        })
        .await
        .context("task worktree settlement worker failed")??;
        decision.install(metadata).map(Some)
    }

    async fn decide_task_worktree_settlement(
        &self,
        binding: &TaskWorktreeSettlementBinding,
        generation: &TaskWorktreeGeneration,
        metadata: serde_json::Value,
    ) -> Result<Decision> {
        let _settler =
            lock_task_worktree_settlement(&self.inner.runtime_db, &binding.task_id).await?;
        let task_id = &binding.task_id;
        if original_task_deletion_fenced(self, task_id)? {
            return Ok(Decision::retain(metadata, task_id, "agent_deleted"));
        }
        let mut cleanup_lease = None;
        let decision = match self
            .inner
            .runtime_db
            .task_worktree_settlements()
            .write_intent(binding)?
        {
            TaskWorktreeIntentWrite::ExistingOutcome(outcome) => {
                return Ok(serde_json::from_value::<Decision>(outcome)?);
            }
            TaskWorktreeIntentWrite::ExistingIntent => {
                // This could have crashed before or after touching Git. No
                // repeat, no inferred AlreadyRemoved, and no fabricated result.
                Decision::retain(metadata, task_id, "worktree_settlement_interrupted")
            }
            TaskWorktreeIntentWrite::Inserted => {
                let mut candidate = metadata.clone();
                let result = async {
                    let (lease, root, verified) = self
                        .reserve_fenced_task_worktree(binding, generation, &candidate)
                        .await?;
                    let lease = cleanup_lease.insert(lease);
                    self.cleanup_fenced_task_worktree(
                        binding,
                        generation,
                        &root,
                        verified,
                        &mut candidate,
                        lease,
                    )
                    .await
                }
                .await;
                match result {
                    Ok(cleanup) => Decision {
                        metadata: candidate,
                        changed_files: cleanup.cleanup.changed_files,
                        audits: cleanup.audits,
                    },
                    Err(error) => {
                        tracing::debug!(task_id, %error, "task worktree cleanup was not proven");
                        let mut decision =
                            Decision::retain(metadata, task_id, "worktree_cleanup_unproven");
                        let error = format!("{error:#}");
                        decision.metadata["cleanup_error"] = serde_json::json!(error);
                        decision.audits[0].data["error"] = serde_json::json!(error);
                        decision
                    }
                }
            }
        };
        self.inner
            .runtime_db
            .task_worktree_settlements()
            .write_outcome(binding, &serde_json::to_value(&decision)?)?;
        // Keep the reservation through Git, archive, and durable settlement,
        // including a retained outcome after a failed cleanup.
        drop(cleanup_lease);
        Ok(decision)
    }

    async fn reserve_fenced_task_worktree(
        &self,
        binding: &TaskWorktreeSettlementBinding,
        generation: &TaskWorktreeGeneration,
        metadata: &serde_json::Value,
    ) -> Result<(
        WorkspaceCleanupLeaseGuard,
        ExecutionRootEntry,
        VerifiedTaskWorktree,
    )> {
        use super::task_worktree_handoff::{
            validate_task_worktree_handoff, TaskWorktreeHandoff, TaskWorktreeHandoffSnapshot,
        };
        use super::workspace::{
            check_worktree_real_references_on, WorktreeCleanupAllowance, WorktreeCleanupChildDetach,
        };
        let host = self
            .inner
            .host_bridge
            .as_ref()
            .context("missing task worktree host")?;
        anyhow::ensure!(
            host.drain_task_worktree_child(&binding.child_id, binding.child_incarnation)
                .await?,
            "task worktree child exit is unproven"
        );
        let verified = self
            .verify_task_worktree_generation(generation, metadata)
            .await?;
        let db = &self.inner.runtime_db;
        let root = db
            .execution_root_entries()
            .get(&binding.execution_root_id)?
            .context("task worktree root disappeared")?;
        let parent_task = db
            .tasks()
            .latest(&binding.task_id)?
            .context("task worktree parent task disappeared")?;
        let parent_state = db
            .agent_states()
            .latest_for_incarnation(&binding.parent_id, binding.parent_incarnation)?
            .context("task worktree parent incarnation is no longer active")?;
        let child_identity = db
            .agent_identities()
            .latest(&binding.child_id)?
            .context("task worktree child identity disappeared")?;
        let child = db
            .agent_states()
            .latest_for_incarnation(&binding.child_id, binding.child_incarnation)?
            .context("task worktree child incarnation is no longer active")?;
        let worktree_path = Path::new(
            metadata["worktree_path"]
                .as_str()
                .context("missing task worktree path")?,
        );
        let worktree_branch = metadata["worktree_branch"]
            .as_str()
            .context("missing task worktree branch")?;
        let handoff = validate_task_worktree_handoff(
            generation,
            TaskWorktreeHandoffSnapshot {
                parent_task: &parent_task,
                parent: (&binding.parent_id, binding.parent_incarnation),
                parent_attached_workspaces: &parent_state.attached_workspaces,
                child_identity: &child_identity,
                child_attached_workspaces: &child.attached_workspaces,
                worktree_path,
                worktree_branch,
                root: &root,
                child_projection: child.active_workspace_entry.as_ref(),
            },
        )?;
        let expected_projection = match handoff {
            TaskWorktreeHandoff::Unprojected => None,
            TaskWorktreeHandoff::Detach {
                expected_projection,
            } => Some(expected_projection),
        };
        // An older child can have a session without a registered projection.
        // Retire only the drained child's session for this exact checkout.
        let legacy_session = child.worktree_session.as_ref().filter(|session| {
            session.worktree_path == root.filesystem_path
                && session.worktree_branch == worktree_branch
        });
        let fence_target = crate::host_registry::CheckoutFenceTarget::from_root_entry(&root);
        let lease =
            host.reserve_real_reference_cleanup_lease(&fence_target, |live_executions| {
                anyhow::ensure!(
                    !original_task_deletion_fenced(self, &binding.task_id)?,
                    "task worktree owner was deletion fenced before handoff"
                );
                let allowance = WorktreeCleanupAllowance::FinishingTask {
                    task_id: &binding.task_id,
                    owner_agent_id: &binding.parent_id,
                    owner_incarnation: Some(binding.parent_incarnation),
                    expected_generation_token: generation.registration_token(),
                    allow_child_projection_before_detach: (expected_projection.is_some()
                        || legacy_session.is_some())
                    .then_some(WorktreeCleanupChildDetach {
                        agent_id: &binding.child_id,
                        incarnation: binding.child_incarnation,
                        allow_active_selection: expected_projection.is_some(),
                        allow_legacy_session_path: legacy_session
                            .map(|_| root.filesystem_path.as_path()),
                    }),
                    drained_aborted_child: None,
                };
                let check_in_tx = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
                    self.ensure_task_worktree_authority_and_child_tasks_on(
                        tx, binding, generation, &root,
                    )?;
                    check_worktree_real_references_on(tx, &root, live_executions, allowance)?;
                    Ok(())
                };
                db.task_worktree_settlements().detach_child_projection(
                    binding,
                    expected_projection,
                    legacy_session,
                    check_in_tx,
                )?;
                Ok(())
            })?;
        Ok((lease, root, verified))
    }

    async fn cleanup_fenced_task_worktree(
        &self,
        binding: &TaskWorktreeSettlementBinding,
        generation: &TaskWorktreeGeneration,
        root: &ExecutionRootEntry,
        verified: VerifiedTaskWorktree,
        metadata: &mut serde_json::Value,
        lease: &WorkspaceCleanupLeaseGuard,
    ) -> Result<ObservedOriginalControlCleanup> {
        anyhow::ensure!(
            self.verify_task_worktree_generation(generation, metadata)
                .await?
                == verified,
            "task worktree presence changed during handoff"
        );
        self.ensure_task_worktree_has_no_competing_reference(binding, generation, root)?;
        anyhow::ensure!(
            !original_task_deletion_fenced(self, &binding.task_id)?,
            "task worktree cleanup authority changed"
        );
        let cleanup = match verified {
            VerifiedTaskWorktree::Present(origin) => {
                let cleanup = cleanup_fenced_original_control_metadata(
                    self,
                    origin,
                    &binding.task_id,
                    metadata,
                    lease,
                )
                .await?;
                anyhow::ensure!(
                    cleanup.cleanup.status != TaskOwnedWorktreeCleanupStatus::AlreadyRemoved,
                    "task worktree disappeared after verification"
                );
                cleanup
            }
            VerifiedTaskWorktree::AlreadyRemoved => {
                let db = &self.inner.runtime_db;
                let workspace = db
                    .workspace_entries()
                    .get(&root.workspace_id)?
                    .context("missing registered task workspace")?;
                let live_executions = self
                    .inner
                    .host_bridge
                    .as_ref()
                    .map(|host| host.live_execution_observations())
                    .transpose()?
                    .unwrap_or_default();
                super::worktree_evidence::archive_absent_with_task_real_references(
                    db,
                    &workspace,
                    root,
                    Some(WorktreeCleanupTask::Completion {
                        task_id: &binding.task_id,
                        owner: &binding.parent_id,
                    }),
                    &live_executions,
                )?;
                self.workspace_state_git_cache()
                    .invalidate_workspace(&workspace.workspace_id);
                metadata["cleanup_status"] = serde_json::json!("already_removed");
                metadata["cleanup_reason"] = serde_json::json!("worktree_path_missing");
                metadata["auto_cleaned_up"] = serde_json::json!(true);
                ObservedOriginalControlCleanup {
                    cleanup: TaskOwnedWorktreeCleanup {
                        changed_files: Vec::new(),
                        status: TaskOwnedWorktreeCleanupStatus::AlreadyRemoved,
                    },
                    audits: vec![AuditEvent::legacy(
                        "task_worktree_cleanup_already_removed",
                        serde_json::json!({
                            "task_id": binding.task_id,
                            "worktree_path": metadata["worktree_path"],
                            "worktree_branch": metadata["worktree_branch"],
                            "reason": "terminal_task_result",
                        }),
                    )],
                }
            }
        };
        Ok(cleanup)
    }

    fn ensure_task_worktree_authority_and_child_tasks_on(
        &self,
        conn: &rusqlite::Connection,
        binding: &TaskWorktreeSettlementBinding,
        generation: &TaskWorktreeGeneration,
        root: &ExecutionRootEntry,
    ) -> Result<()> {
        let registration = root
            .worktree
            .as_ref()
            .context("missing task worktree registration")?;
        let parent_is_registrar = generation.matches_parent_registrar(
            registration,
            (&binding.parent_id, binding.parent_incarnation),
        );
        let required_registrar = if parent_is_registrar {
            binding.parent_id.as_str()
        } else {
            binding.child_id.as_str()
        };
        anyhow::ensure!(
            registration
                .authorized_agent_ids
                .iter()
                .any(|id| id == required_registrar)
                && registration.authorized_agent_ids.iter().all(|id| {
                    id == &binding.child_id || (parent_is_registrar && id == &binding.parent_id)
                }),
            "task worktree authorization is revoked or shared with another agent"
        );
        let parent_state =
            crate::runtime_db::repositories::projected_agent_state_on(conn, &binding.parent_id)?
                .context("task worktree parent state disappeared")?;
        anyhow::ensure!(
            parent_state
                .attached_workspaces
                .iter()
                .any(|ws| ws == &root.workspace_id),
            "task worktree parent workspace access was revoked"
        );
        let child_has_live_task: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM tasks
                WHERE task_id != ?1
                  AND owner_agent_id = ?2
                  AND status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')
            )",
            rusqlite::params![binding.task_id, binding.child_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !child_has_live_task,
            "drained child still has another nonterminal task"
        );
        Ok(())
    }

    fn ensure_task_worktree_has_no_competing_reference(
        &self,
        binding: &TaskWorktreeSettlementBinding,
        generation: &TaskWorktreeGeneration,
        root: &ExecutionRootEntry,
    ) -> Result<()> {
        use super::workspace::{
            check_worktree_real_references_on, WorktreeCleanupAllowance, WorktreeCleanupChildDetach,
        };
        let live_executions = self
            .inner
            .host_bridge
            .as_ref()
            .map(|host| host.live_execution_observations())
            .transpose()?
            .unwrap_or_default();
        let allowance = WorktreeCleanupAllowance::FinishingTask {
            task_id: &binding.task_id,
            owner_agent_id: &binding.parent_id,
            owner_incarnation: Some(binding.parent_incarnation),
            expected_generation_token: generation.registration_token(),
            allow_child_projection_before_detach: None,
            drained_aborted_child: None,
        };
        self.inner.runtime_db.with_read(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
                .context("begin consistent task worktree reference check snapshot")?;
            self.ensure_task_worktree_authority_and_child_tasks_on(&tx, binding, generation, root)?;
            check_worktree_real_references_on(&tx, root, &live_executions, allowance)?;
            Ok(())
        })
    }
}
