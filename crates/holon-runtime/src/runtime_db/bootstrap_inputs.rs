//! Cold-bootstrap queue posture and scoped input reads. Pending queue metadata
//! does not require the corresponding Message to be readable.
use anyhow::{ensure, Result};
use holon_client::wire::RuntimeStartupQueueFailure;
#[cfg(test)]
use rusqlite::params;
use rusqlite::Transaction;

use super::{
    context_inputs::{ContextDurableRead, ContextScopeFacts},
    repositories, RuntimeDb,
};
use crate::{
    queue::{QueuePostureFacts, QueueSelection, RuntimeQueue},
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::InputEvidenceScope,
    },
    types::{MessageEnvelope, Priority, QueueEntryStatus},
};

pub(crate) struct BootstrapPendingMetadata {
    pub facts: ContextScopeFacts,
    pub count: usize,
    pub posture: QueuePostureFacts,
}

pub(crate) struct PreparedPendingQueue {
    pub metadata: BootstrapPendingMetadata,
    pub queue: RuntimeQueue,
    pub scheduler_events: super::current_query::SchedulerEventFacts,
}

/// Count/preflight and payload acquisition share this exact transaction.
pub(crate) struct PendingQueueRead<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: &'tx InputEvidenceScope,
    pub count: usize,
    pub posture: QueuePostureFacts,
}

impl RuntimeDb {
    /// Only a queue UPDATE rejected inside a proven rolled-back startup
    /// transaction qualifies. A target row is not evidence that the fault
    /// is exclusive to that row's owner.
    pub fn startup_queue_recovery_failure(
        error: &anyhow::Error,
    ) -> Option<RuntimeStartupQueueFailure> {
        let persistence = error.downcast_ref::<super::PersistenceFailure>()?;
        if persistence.operation() != Some(super::transitions::STARTUP_RUNTIME_RECOVERY_OPERATION)
            || persistence.phase() != super::PersistenceFailurePhase::Callback
            || persistence.certainty() != super::PersistenceCertainty::DefinitelyNotCommitted
            || error
                .downcast_ref::<repositories::QueueCompareAndSetSqlFailure>()
                .is_none()
            || error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                != Some(rusqlite::ErrorCode::ConstraintViolation)
        {
            return None;
        }
        Some(RuntimeStartupQueueFailure::QueueRecoveryWriteFailedUnknownScope)
    }

    pub(crate) fn bootstrap_scope_facts(
        &self,
        scope: &InputEvidenceScope,
    ) -> Result<ContextScopeFacts> {
        self.read_for_preparation(|tx| current_scope_facts_tx(tx, scope))
    }

    pub(crate) fn bootstrap_pending_metadata(
        &self,
        scope: &InputEvidenceScope,
        budget: &InputEvidenceBudgetLedger,
    ) -> Result<BootstrapPendingMetadata> {
        self.read_for_preparation(|tx| pending_metadata_tx(tx, scope, budget))
    }
}

pub(super) fn current_scope_facts_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<ContextScopeFacts> {
    current_scope_facts_inner_tx(
        tx,
        scope,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
    )
}
fn current_scope_facts_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
) -> Result<ContextScopeFacts> {
    let facts = ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?;
    ensure!(
        facts.identity.as_ref().is_some_and(|identity| {
            identity.agent_id == scope.agent_id
                && identity.incarnation == scope.identity_incarnation
                && liveness.accepts(identity.status)
        }),
        "bootstrap pending inputs require the reserved current identity"
    );
    Ok(facts)
}

pub(crate) fn pending_metadata_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
) -> Result<BootstrapPendingMetadata> {
    pending_metadata_inner_tx(
        tx,
        scope,
        budget,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
    )
}
pub(crate) fn pending_metadata_for_input_recovery_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
) -> Result<BootstrapPendingMetadata> {
    pending_metadata_inner_tx(
        tx,
        scope,
        budget,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery,
    )
}
fn pending_metadata_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
) -> Result<BootstrapPendingMetadata> {
    let facts = current_scope_facts_inner_tx(tx, scope, liveness)?;
    let pending = prepare_pending_queue_read_tx(tx, scope, budget)?;
    Ok(BootstrapPendingMetadata {
        facts,
        count: pending.count,
        posture: pending.posture,
    })
}

pub(crate) fn prepare_pending_queue_read_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &'tx InputEvidenceScope,
    _budget: &InputEvidenceBudgetLedger,
) -> Result<PendingQueueRead<'tx, 'conn>> {
    let (count, has_queued, has_interrupted): (i64, bool, bool) = tx.query_row(
        "SELECT COUNT(*),
                COALESCE(MAX(status='queued'),0), COALESCE(MAX(status='interrupted'),0)
         FROM queue_entries
         WHERE agent_id=?1 AND status IN ('queued','interrupted')",
        [&scope.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let count = usize::try_from(count)?;
    Ok(PendingQueueRead {
        tx,
        scope,
        count,
        posture: QueuePostureFacts {
            pending: count,
            has_queued,
            has_interrupted,
        },
    })
}

pub(crate) fn bootstrap_pending_queue_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
) -> Result<PreparedPendingQueue> {
    let facts = current_scope_facts_tx(tx, scope)?;
    let pending = prepare_pending_queue_read_tx(tx, scope, budget)?;
    let metadata = BootstrapPendingMetadata {
        facts,
        count: pending.count,
        posture: pending.posture,
    };
    let queue = pending.read_queue()?;
    let scheduler_events = super::current_query::SchedulerEventFacts::read(tx, &scope.agent_id)?;
    Ok(PreparedPendingQueue {
        metadata,
        queue,
        scheduler_events,
    })
}

impl PendingQueueRead<'_, '_> {
    /// Scheduling only: do not touch the Message table or decode a body.
    pub(crate) fn read_queue(&self) -> Result<RuntimeQueue> {
        let mut statement = self.tx.prepare(
            "SELECT q.message_id, q.priority, o.message_seq,
                    COALESCE(o.created_at,q.created_at), COALESCE(o.task_rejoin,0),
                    COALESCE(o.operator_barrier,0), COALESCE(o.operator_label,0),
                    o.recovery_owner, COALESCE(o.result_scanner,0), o.lineage_root
             FROM queue_entries q LEFT JOIN queue_dispatch_order o
                 ON o.agent_id=q.agent_id AND o.message_id=q.message_id
             WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted')
             ORDER BY q.updated_at, q.created_at, q.message_id DESC",
        )?;
        let mut sequenced = Vec::new();
        let mut unsequenced = Vec::new();
        for row in statement.query_map([&self.scope.agent_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, bool>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, bool>(8)?,
                row.get::<_, Option<String>>(9)?,
            ))
        })? {
            let (
                id,
                priority,
                sequence,
                created_at,
                task_rejoin,
                operator_barrier,
                operator_label,
                recovery_owner,
                result_scanner,
                lineage_root,
            ) = row?;
            let priority = match priority.as_str() {
                "interject" | "interrupt" => Priority::Interject,
                "next" => Priority::Next,
                "normal" => Priority::Normal,
                "background" => Priority::Background,
                _ => anyhow::bail!("pending queue contains an unknown priority"),
            };
            let entry = QueueSelection {
                id,
                priority,
                task_rejoin,
                operator_barrier,
                operator_label,
                recovery_owner,
                result_scanner,
                lineage_root,
            };
            if let Some(sequence) = sequence {
                sequenced.push((entry, created_at, sequence));
            } else {
                unsequenced.push((entry, created_at));
            }
        }
        ensure!(
            sequenced.len() + unsequenced.len() == self.count,
            "pending queue count differs within its read snapshot"
        );
        sequenced.sort_by(|(left, time_a, seq_a), (right, time_b, seq_b)| {
            (&left.priority, seq_a, time_a).cmp(&(&right.priority, seq_b, time_b))
        });
        unsequenced.sort_by(|(left, time_a), (right, time_b)| {
            (&left.priority, time_a).cmp(&(&right.priority, time_b))
        });
        let mut sequenced = sequenced.into_iter().peekable();
        let mut unsequenced = unsequenced.into_iter().peekable();
        let mut queue = RuntimeQueue::default();
        // Compare an unsequenced legacy row by creation time without
        // reordering sequenced rows, even if the wall clock moved backwards.
        while let (Some((known, time_a, _)), Some((legacy, time_b))) =
            (sequenced.peek(), unsequenced.peek())
        {
            if (&known.priority, time_a) <= (&legacy.priority, time_b) {
                queue.push_selection(sequenced.next().expect("peeked queue row").0);
            } else {
                queue.push_selection(unsequenced.next().expect("peeked queue row").0);
            }
        }
        for (entry, ..) in sequenced {
            queue.push_selection(entry);
        }
        for (entry, _) in unsequenced {
            queue.push_selection(entry);
        }
        Ok(queue)
    }

    pub(crate) fn read_messages(self) -> Result<Vec<MessageEnvelope>> {
        let Self {
            tx, scope, count, ..
        } = self;
        let mut statement = tx.prepare(
        "SELECT q.message_id,q.agent_id,q.status,q.payload_json,m.message_id,m.agent_id,m.message_seq,m.payload_json
         FROM queue_entries q JOIN messages m ON m.message_id=q.message_id
         WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted')
         ORDER BY q.updated_at ASC,q.created_at ASC,q.message_id DESC")?;
        let mut messages = Vec::with_capacity(count);
        for row in statement.query_map([&scope.agent_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, String>(7)?,
            ))
        })? {
            let (
                queue_id,
                queue_agent,
                status,
                queue_payload,
                message_id,
                message_agent,
                message_seq,
                payload,
            ) = row?;
            let queue = repositories::decode_queue_entry_payload(&queue_payload)?;
            let message = repositories::decode_message_payload(&payload)?;
            ensure!(
                queue.message_id == queue_id
                    && queue.agent_id == queue_agent
                    && queue.agent_id == scope.agent_id
                    && serde_json::to_value(&queue.status)?.as_str() == Some(status.as_str())
                    && matches!(
                        queue.status,
                        QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                    ),
                "bootstrap queue columns differ from canonical payload"
            );
            ensure!(
                message.id == message_id
                    && message.id == queue_id
                    && message.agent_id == message_agent
                    && message.agent_id == scope.agent_id
                    && message.message_seq.map(i64::try_from).transpose()? == message_seq,
                "bootstrap pending Message columns differ from canonical payload"
            );
            messages.push(message);
        }
        ensure!(
            messages.len() == count,
            "bootstrap queue changed within its read snapshot"
        );
        messages.sort_by(|left, right| match (left.message_seq, right.message_seq) {
            (Some(left_seq), Some(right_seq)) => left_seq
                .cmp(&right_seq)
                .then_with(|| left.created_at.cmp(&right.created_at)),
            _ => left.created_at.cmp(&right.created_at),
        });
        Ok(messages)
    }
}

#[cfg(any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b"))]
#[cfg(test)]
mod tests;
