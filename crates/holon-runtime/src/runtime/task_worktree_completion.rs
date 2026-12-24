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
        let child = db
            .agent_states()
            .latest_for_incarnation(&binding.child_id, binding.child_incarnation)?
            .context("task worktree child incarnation is no longer active")?;
        let occupancies = db
            .workspace_occupancies()
            .latest_all()?
            .into_iter()
            .filter(|occupancy| {
                occupancy.execution_root_id == root.execution_root_id
                    && occupancy.released_at.is_none()
            })
            .collect::<Vec<_>>();
        let handoff = validate_task_worktree_handoff(
            generation,
            TaskWorktreeHandoffSnapshot {
                parent_task_id: &binding.task_id,
                parent: (&binding.parent_id, binding.parent_incarnation),
                child_id: &binding.child_id,
                child_incarnation: binding.child_incarnation,
                worktree_path: Path::new(
                    metadata["worktree_path"]
                        .as_str()
                        .context("missing task worktree path")?,
                ),
                worktree_branch: metadata["worktree_branch"]
                    .as_str()
                    .context("missing task worktree branch")?,
                root: &root,
                child_projection: child.active_workspace_entry.as_ref(),
                active_occupancies: &occupancies,
            },
        )?;
        let expected = match handoff {
            TaskWorktreeHandoff::Unprojected => None,
            TaskWorktreeHandoff::Detach {
                expected_projection,
                expected_occupancy,
            } => Some((expected_projection, expected_occupancy)),
        };
        // An older child can have a session without a registered projection.
        // Retire only the drained child's session for this exact checkout.
        let legacy_session = child.worktree_session.as_ref().filter(|session| {
            session.worktree_path == root.filesystem_path
                && Some(session.worktree_branch.as_str()) == metadata["worktree_branch"].as_str()
        });
        let lease = host.reserve_task_worktree_cleanup_lease(
            &binding.execution_root_id,
            expected.map(|(_, occupancy)| occupancy),
            || {
                anyhow::ensure!(
                    !original_task_deletion_fenced(self, &binding.task_id)?,
                    "task worktree owner was deletion fenced before handoff"
                );
                self.ensure_task_worktree_has_no_competing_reference(binding, generation, &root)?;
                if expected.is_some() || legacy_session.is_some() {
                    db.task_worktree_settlements().detach_child_projection(
                        binding,
                        expected,
                        legacy_session,
                    )?;
                }
                Ok(())
            },
        )?;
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
                super::worktree_evidence::archive_absent_with_task(
                    db,
                    &workspace,
                    root,
                    Some(WorktreeCleanupTask::Completion {
                        task_id: &binding.task_id,
                        owner: &binding.parent_id,
                    }),
                )?;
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

    fn ensure_task_worktree_has_no_competing_reference(
        &self,
        binding: &TaskWorktreeSettlementBinding,
        generation: &TaskWorktreeGeneration,
        root: &ExecutionRootEntry,
    ) -> Result<()> {
        let db = &self.inner.runtime_db;
        let path = root.filesystem_path.as_path();
        let root_id = root.execution_root_id.as_str();
        let registration = root
            .worktree
            .as_ref()
            .context("missing task worktree registration")?;
        // The parent is the registrar of a registry-backed checkout, not a
        // competing user. Its live projections and tasks still block cleanup.
        let parent_is_registrar = generation.matches_parent_registrar(
            registration,
            (&binding.parent_id, binding.parent_incarnation),
        );
        anyhow::ensure!(
            registration
                .authorized_agent_ids
                .iter()
                .all(|id| id == &binding.child_id
                    || (parent_is_registrar && id == &binding.parent_id)),
            "task worktree is shared with another agent"
        );
        let points_inside = |candidate: &Path| {
            candidate.starts_with(path)
                || std::fs::canonicalize(candidate).is_ok_and(|actual| actual.starts_with(path))
        };
        let current_root = db
            .execution_root_entries()
            .get(root_id)?
            .context("task worktree registration missing")?;
        anyhow::ensure!(current_root == *root, "task worktree registration changed");
        for other in db.execution_root_entries().latest_all_file_roots()? {
            if other.execution_root_id != root_id && !other.removed {
                anyhow::ensure!(
                    !points_inside(&other.filesystem_path),
                    "competing execution root references the task worktree"
                );
            }
        }
        for state in db.agent_states().latest_all()? {
            let Some(projection) = state.active_workspace_entry else {
                continue;
            };
            if state.id != binding.child_id {
                anyhow::ensure!(
                    projection.execution_root_id != root_id
                        && !points_inside(&projection.execution_root)
                        && !points_inside(&projection.cwd),
                    "another agent still references the task worktree"
                );
            }
        }
        for task in db.tasks().live_other_than(&binding.task_id)? {
            anyhow::ensure!(
                task.agent_id != binding.child_id
                    && !task.detail.as_ref().is_some_and(|detail| references_root(
                        detail,
                        root_id,
                        &points_inside
                    )),
                "another live task still references the task worktree"
            );
        }
        Ok(())
    }
}

fn references_root(
    detail: &serde_json::Value,
    root_id: &str,
    points_inside: &impl Fn(&Path) -> bool,
) -> bool {
    match detail {
        serde_json::Value::Object(fields) => fields
            .values()
            .any(|value| references_root(value, root_id, points_inside)),
        serde_json::Value::Array(items) => items
            .iter()
            .any(|value| references_root(value, root_id, points_inside)),
        serde_json::Value::String(value) => {
            value == root_id || (Path::new(value).is_absolute() && points_inside(Path::new(value)))
        }
        _ => false,
    }
}
