//! Owned original Stop FS continuation. No transaction survives a Git await.
use super::*;
use crate::{
    runtime::{
        cleanup_frozen_worktree, input_evidence_budget::InputEvidenceBudgetLedger,
        FrozenWorktreeCleanup, ObservedWorktreeCleanup, TaskOwnedWorktreeCleanupStatus,
    },
    runtime_db::{
        input_mutation_receipts::{PreparedInputMutation, TaskStopReceiptBinding},
        task_snapshot::TaskDomainLoadRequest,
        task_stop::{self, TaskStopRecord, TaskStopWorktreeState},
        transitions::PreparedInputTransition,
    },
    types::AuditEvent,
};

/// Derived result of the gated original FS operation. SQL/serde cannot mint it.
pub(crate) struct TaskStopWorktreeCleanupObserved {
    original: PreparedInputMutation,
    binding: TaskStopReceiptBinding,
    status: TaskStopWorktreeState,
    at: chrono::DateTime<Utc>,
    audits: Vec<AuditEvent>,
    producer: Option<Arc<TaskStopWorktreeProducerExit>>,
}
impl TaskStopWorktreeCleanupObserved {
    fn from_actual(
        original: &TaskStopRecord,
        at: chrono::DateTime<Utc>,
        observed: ObservedWorktreeCleanup,
        producer: Arc<TaskStopWorktreeProducerExit>,
        request: &TaskDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<Self> {
        anyhow::ensure!(
            producer.matches(original),
            "original producer group proof changed"
        );
        let status = match observed.status {
            TaskOwnedWorktreeCleanupStatus::Cleaned => TaskStopWorktreeState::Removed,
            TaskOwnedWorktreeCleanupStatus::AlreadyRemoved => TaskStopWorktreeState::AlreadyRemoved,
            TaskOwnedWorktreeCleanupStatus::Retained => TaskStopWorktreeState::Retained,
            TaskOwnedWorktreeCleanupStatus::Failed => TaskStopWorktreeState::Failed,
        };
        Self::new(
            original,
            at,
            status,
            observed.audits,
            Some(producer),
            request,
            ledger,
        )
    }
    fn retained(
        original: &TaskStopRecord,
        at: chrono::DateTime<Utc>,
        reason: &'static str,
        request: &TaskDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<Self> {
        let event = AuditEvent::legacy(
            "task_worktree_cleanup_retained",
            json!({
            "task_id":original.intent.task.key.id,"reason":reason,"cleanup_trigger":"task_stop"}),
        );
        Self::new(
            original,
            at,
            TaskStopWorktreeState::Retained,
            vec![event],
            None,
            request,
            ledger,
        )
    }
    fn retained_target(
        original: &TaskStopRecord,
        at: chrono::DateTime<Utc>,
        mut metadata: serde_json::Value,
        reason: &'static str,
        request: &TaskDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<Self> {
        anyhow::ensure!(metadata.is_object(), "invalid task-owned worktree metadata");
        metadata["cleanup_status"] = json!("retained");
        metadata["cleanup_reason"] = json!(reason);
        metadata["retained_for_review"] = json!(true);
        metadata["cleanup_owner_task_id"] = json!(original.intent.task.key.id);
        metadata["auto_cleaned_up"] = json!(false);
        Self::new(
            original,
            at,
            TaskStopWorktreeState::Retained,
            vec![AuditEvent::legacy(
                "task_worktree_cleanup_retained",
                json!({
                    "task_id": original.intent.task.key.id,
                    "worktree": metadata,
                    "reason": reason,
                    "cleanup_trigger": "task_stop",
                }),
            )],
            None,
            request,
            ledger,
        )
    }
    fn new(
        original: &TaskStopRecord,
        at: chrono::DateTime<Utc>,
        status: TaskStopWorktreeState,
        audits: Vec<AuditEvent>,
        producer: Option<Arc<TaskStopWorktreeProducerExit>>,
        _request: &TaskDomainLoadRequest,
        _ledger: &InputEvidenceBudgetLedger,
    ) -> Result<Self> {
        Ok(Self {
            original: original.prepared.clone(),
            binding: original.receipt_binding(),
            status,
            at,
            audits,
            producer,
        })
    }
    pub(crate) fn matches(&self, record: &TaskStopRecord) -> bool {
        self.original == record.prepared
            && self.binding == record.receipt_binding()
            && (!matches!(
                self.status,
                TaskStopWorktreeState::Removed | TaskStopWorktreeState::AlreadyRemoved
            ) || self
                .producer
                .as_ref()
                .is_some_and(|exit| exit.matches(record)))
    }
    pub(crate) fn status(&self) -> TaskStopWorktreeState {
        self.status
    }
    pub(crate) fn at(&self) -> chrono::DateTime<Utc> {
        self.at
    }
    pub(crate) fn audit_events(&self) -> &[AuditEvent] {
        &self.audits
    }
}
impl RuntimeHostBridge {
    pub(crate) fn finish_original_task_stop_worktree(
        &self,
        original: Arc<TaskStopRecord>,
        exit: Arc<TaskStopWorktreeProducerExit>,
        request: TaskDomainLoadRequest,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            self.host()?
                .finish_original_task_stop_worktree_owned(original, exit, request)
                .await
        })
    }
}
impl RuntimeHost {
    async fn finish_original_task_stop_worktree_owned(
        &self,
        original: Arc<TaskStopRecord>,
        exit: Arc<TaskStopWorktreeProducerExit>,
        request: TaskDomainLoadRequest,
    ) -> Result<()> {
        let probe = PreparedInputTransition::task_stop_worktree_cleanup_request(&original)?;
        let mut scopes = vec![(
            original.intent.task.scope.agent_id.clone(),
            original.intent.task.scope.identity_incarnation,
        )];
        if let Some(child) = &original.intent.child {
            scopes.push((
                child.scope.agent_id.clone(),
                child.scope.identity_incarnation,
            ));
        }
        scopes.sort();
        scopes.dedup();
        anyhow::ensure!(
            scopes.windows(2).all(|pair| pair[0].0 != pair[1].0),
            "worktree original group aliases parent and child identity"
        );
        let mut bootstrap = Vec::with_capacity(scopes.len());
        for (id, _) in &scopes {
            bootstrap.push(self.agent_bootstrap_lock(id).lock_owned().await);
        }
        // reserve reconciles the original Unknown/ACK before any Git side effect.
        // A failed fresh resolution leaves the gate closed and returns here.
        let reservations = self.reserve_mutation_scopes(&scopes).await?;
        let replay = self.runtime_db().transaction(|tx| {
            crate::runtime_db::transitions::task_stop_worktree_receipt_exists_tx(tx, &probe)
        })?;
        if replay {
            drop(reservations);
            drop(bootstrap);
            self.bridge()
                .commit_task_stop_phase_metadata(probe, request)
                .await?;
            return Ok(());
        }
        let loaded = self.runtime_db().transaction(|tx| {
            task_stop::load_task_stop_by_sequence_tx(
                tx,
                &original.intent.task.scope,
                original.effect_seq,
            )
        })?;
        let current = loaded
            .records
            .first()
            .context("original worktree Stop missing")?;
        anyhow::ensure!(
            current.prepared == original.prepared
                && current.receipt_binding() == original.receipt_binding(),
            "worktree original Stop address differs"
        );
        if current.progress.worktree != TaskStopWorktreeState::Pending {
            return Ok(());
        }
        let at = std::cmp::max(Utc::now(), current.updated_at);
        let observation = if !exit.matches(current) {
            TaskStopWorktreeCleanupObserved::retained(
                current,
                at,
                "producer_exit_unavailable",
                &request,
                &self.inner.input_evidence_budget,
            )?
        } else {
            let facts: Option<task_stop::OriginalTaskStopWorktreeRead> = self
                .runtime_db()
                .transaction(|tx| task_stop::prepare_original_task_stop_worktree_tx(tx, current))?;
            if let Some(mut facts) = facts {
                use task_stop::OriginalTaskStopWorktreeDisposition::*;
                let retain_reason = match facts.disposition {
                    RetainDeletedTarget => Some("agent_deleted"),
                    RetainUnprovenTarget => Some("task_target_unproven"),
                    RequireOriginalChildTeardown { identity_revision }
                        if exit.proves_original_child_teardown(current, identity_revision) =>
                    {
                        None
                    }
                    RequireOriginalChildTeardown { .. } => Some("original_child_teardown_unproven"),
                };
                if let Some(reason) = retain_reason {
                    TaskStopWorktreeCleanupObserved::retained_target(
                        current,
                        at,
                        facts.metadata,
                        reason,
                        &request,
                        &self.inner.input_evidence_budget,
                    )?
                } else {
                    let frozen = FrozenWorktreeCleanup::new(facts.execution, facts.repo_root)?
                        .with_registry(self.inner.runtime_db.clone(), Some(self.bridge()))
                        .with_finishing_task(
                            crate::runtime_db::repositories::WorktreeCleanupTask::OriginalStop {
                                record: current,
                                exit: &exit,
                            },
                        );
                    let actual = cleanup_frozen_worktree(
                        frozen,
                        &current.intent.task.key.id,
                        &mut facts.metadata,
                        "task_stop",
                    )
                    .await?;
                    TaskStopWorktreeCleanupObserved::from_actual(
                        current,
                        std::cmp::max(Utc::now(), at),
                        actual,
                        exit,
                        &request,
                        &self.inner.input_evidence_budget,
                    )?
                }
            } else {
                TaskStopWorktreeCleanupObserved::retained(
                    current,
                    at,
                    "original_association_unavailable",
                    &request,
                    &self.inner.input_evidence_budget,
                )?
            }
        };
        let prepared = PreparedInputTransition::task_stop_worktree_cleanup_observed(
            current,
            Arc::new(observation),
        )?;
        // The phase actor reserves its own original parent owner. Never nest it
        // beneath the FS reservation, or hold SQLite while crossing Git/FS.
        drop(reservations);
        drop(bootstrap);
        self.bridge()
            .commit_task_stop_phase_metadata(prepared, request)
            .await?;
        Ok(())
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
#[path = "task_stop_worktree_tests.rs"]
mod tests;
