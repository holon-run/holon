//! Bounded cold-bootstrap inputs. Metadata fixes the read view and rejects an
//! oversized accepted queue before any Message payload is materialized.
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
    queue::QueuePostureFacts,
    runtime::{
        input_evidence_budget::{InputEvidenceBudgetLedger, PendingBodyCharge},
        resident_input_evidence::InputEvidenceScope,
    },
    types::{MessageEnvelope, QueueEntryStatus},
};

pub(crate) struct BootstrapPendingMetadata {
    pub facts: ContextScopeFacts,
    pub count: usize,
    pub posture: QueuePostureFacts,
}

pub(crate) struct PreparedPendingQueue {
    pub metadata: BootstrapPendingMetadata,
    pub messages: Vec<MessageEnvelope>,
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

    /// Reader checkout and transaction errors are not evidence of queue failure.
    pub fn check_startup_queue(&self) -> Result<Option<RuntimeStartupQueueFailure>> {
        self.read_for_preparation(|tx| {
            let has_table = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema
                               WHERE name='queue_entries' AND type='table')",
                [],
                |row| row.get::<_, bool>(0),
            )?;
            if !has_table {
                return Ok(Some(RuntimeStartupQueueFailure::SharedQueueSchemaUnavailable));
            }
            // Inspect the result metadata rather than using a PRAGMA on the
            // protected reader, then touch the relation without decoding entries.
            let inspect = || -> rusqlite::Result<_> {
                let columns = tx.prepare("SELECT * FROM main.queue_entries LIMIT 0")?;
                let names = columns.column_names();
                if ![
                    "message_id", "agent_id", "priority", "status", "created_at",
                    "updated_at", "payload_json",
                ]
                .iter()
                .all(|column| names.contains(column))
                {
                    return Ok(Some(RuntimeStartupQueueFailure::SharedQueueSchemaUnavailable));
                }
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM main.queue_entries NOT INDEXED)",
                    [],
                    |row| row.get::<_, bool>(0),
                )?;
                Ok(None)
            };
            match inspect() {
                Ok(evidence) => Ok(evidence),
                Err(error) => {
                    tracing::warn!(sqlite_code = ?error.sqlite_error_code(), "startup queue read failed");
                    Ok(Some(RuntimeStartupQueueFailure::QueueReadFailedUnknownScope))
                }
            }
        })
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

fn current_scope_facts_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<ContextScopeFacts> {
    current_scope_facts_inner_tx(tx, scope, false)
}
fn current_scope_facts_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    original_recovery: bool,
) -> Result<ContextScopeFacts> {
    let facts = ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?;
    ensure!(
        facts
            .identity
            .as_ref()
            .is_some_and(|identity| identity.agent_id == scope.agent_id
                && identity.incarnation == scope.identity_incarnation
                && (identity.status == crate::types::AgentRegistryStatus::Active
                    || (original_recovery
                        && identity.status == crate::types::AgentRegistryStatus::Deleting))),
        "bootstrap pending inputs require the reserved current identity"
    );
    Ok(facts)
}

pub(crate) fn pending_metadata_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
) -> Result<BootstrapPendingMetadata> {
    pending_metadata_inner_tx(tx, scope, budget, false)
}
pub(crate) fn pending_metadata_for_input_recovery_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
) -> Result<BootstrapPendingMetadata> {
    pending_metadata_inner_tx(tx, scope, budget, true)
}
fn pending_metadata_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
    original_recovery: bool,
) -> Result<BootstrapPendingMetadata> {
    let facts = current_scope_facts_inner_tx(tx, scope, original_recovery)?;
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
    budget: &InputEvidenceBudgetLedger,
) -> Result<PendingQueueRead<'tx, 'conn>> {
    let (count, payload_bytes, missing, has_queued, has_interrupted): (i64, i64, i64, bool, bool) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(length(CAST(q.payload_json AS BLOB)) + COALESCE(length(CAST(m.payload_json AS BLOB)),0)),0),
                COALESCE(SUM(CASE WHEN m.message_id IS NULL OR m.agent_id != q.agent_id THEN 1 ELSE 0 END),0),
                COALESCE(MAX(q.status='queued'),0), COALESCE(MAX(q.status='interrupted'),0)
         FROM queue_entries q LEFT JOIN messages m ON m.message_id=q.message_id
         WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted')",
        [&scope.agent_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let count = u64::try_from(count)?;

    // Observe envelope/queue bytes without a cumulative admission quota;
    // only exact typed MessageBody bytes below become logical Accepted charges.
    budget.preflight_actual_pending(scope, count, u64::try_from(payload_bytes)?)?;
    ensure!(
        missing == 0,
        "canonical pending queue has no same-agent Message"
    );
    Ok(PendingQueueRead {
        tx,
        scope,
        count: usize::try_from(count)?,
        posture: QueuePostureFacts {
            pending: usize::try_from(count)?,
            has_queued,
            has_interrupted,
        },
    })
}

pub(crate) fn pending_queue_inputs_tx(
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
    let messages = pending.read_messages()?;
    let scheduler_events = super::current_query::SchedulerEventFacts::read(tx, &scope.agent_id)?;
    Ok(PreparedPendingQueue {
        metadata,
        messages,
        scheduler_events,
    })
}

impl PendingQueueRead<'_, '_> {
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

pub(crate) fn pending_queue_inputs_and_charges_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
) -> Result<PreparedPendingQueue> {
    let pending = pending_queue_inputs_tx(tx, scope, budget)?;
    let charges = pending
        .messages
        .iter()
        .map(|message| {
            Ok(PendingBodyCharge {
                message_id: message.id.clone(),
                body_bytes: crate::runtime::input_evidence_budget::serialized_bytes(&message.body)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    budget.install_actual_pending(scope, &charges)?;
    Ok(pending)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::StateMemoryLimits,
        runtime::input_evidence_budget::InputEvidenceBudgetError,
        runtime_db::evidence::{
            append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx,
        },
        runtime_db::repositories::upsert_queue_entry_tx,
        types::{
            AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState,
            AgentVisibility, AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority,
            QueueEntryRecord,
        },
    };
    fn fixture() -> Result<(
        tempfile::TempDir,
        RuntimeDb,
        InputEvidenceScope,
        MessageEnvelope,
    )> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        let scope = InputEvidenceScope {
            agent_id: "bootstrap-inputs".into(),
            identity_incarnation: 1,
        };
        let message = db.transaction(|tx| {
            upsert_agent_identity_tx(
                tx,
                &AgentIdentityRecord::new(
                    &scope.agent_id,
                    AgentKind::Named,
                    AgentVisibility::Public,
                    AgentOwnership::SelfOwned,
                    AgentProfilePreset::PublicNamed,
                    None,
                    None,
                ),
            )?;
            let mut state = AgentState::new(&scope.agent_id);
            state.pending = 1;
            upsert_agent_state_tx(tx, &state)?;
            let message = MessageEnvelope::new(
                &scope.agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "accepted".into(),
                },
            );
            let (message, _) = append_message_tx(tx, &message)?;
            upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: message.id.clone(),
                    agent_id: scope.agent_id.clone(),
                    priority: message.priority.clone(),
                    status: QueueEntryStatus::Queued,
                    created_at: message.created_at,
                    updated_at: message.created_at,
                },
            )?;
            Ok(message)
        })?;
        Ok((dir, db, scope, message))
    }

    #[test]
    fn bootstrap_metadata_reads_refresh_canonical_facts_between_independent_phases() -> Result<()> {
        let (dir, db, scope, _message) = fixture()?;
        let other = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        let facts = db.bootstrap_scope_facts(&scope)?;
        let mut identity = facts.identity.clone().expect("current identity");
        let mut state = facts.into_owned_state()?.expect("current state");
        state.turn_index += 1;
        other.transaction(|tx| upsert_agent_state_tx(tx, &state))?;

        let pending = db.bootstrap_pending_metadata(&scope, &budget)?;
        assert_eq!(pending.count, 1);
        assert_eq!(
            pending.facts.into_owned_state()?.expect("fresh state"),
            state
        );
        assert_eq!(
            db.bootstrap_scope_facts(&scope)?
                .into_owned_state()?
                .expect("fresh scope facts"),
            state
        );
        identity.status = crate::types::AgentRegistryStatus::Deleted;
        identity.deleted_at = Some(identity.updated_at);
        other.agent_identities().upsert(&identity)?;
        for error in [
            db.bootstrap_scope_facts(&scope)
                .err()
                .expect("retired scope"),
            db.bootstrap_pending_metadata(&scope, &budget)
                .err()
                .expect("retired pending scope"),
        ] {
            assert!(
                error
                    .to_string()
                    .contains("bootstrap pending inputs require the reserved current identity"),
                "{error:#}"
            );
        }
        Ok(())
    }

    #[test]
    fn cold_pending_read_ignores_unselected_history_and_installs_exact_body_charge() -> Result<()> {
        let (_dir, db, scope, message) = fixture()?;
        db.transaction(|tx| {
            let mut history = message.clone();
            history.id = "unselected-history".into();
            history.message_seq = None;
            append_message_tx(tx, &history)?;
            // Raw corruption must reach the reader rather than the JSON index.
            tx.execute_batch("DROP INDEX idx_messages_agent_trusted_operator;")?;
            tx.execute(
                "UPDATE messages SET payload_json='not JSON' WHERE message_id='unselected-history'",
                [],
            )?;
            Ok(())
        })?;
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        let inputs =
            db.transaction(|tx| pending_queue_inputs_and_charges_tx(tx, &scope, &budget))?;
        assert_eq!(inputs.messages, vec![message.clone()]);
        assert_eq!(inputs.metadata.count, 1);
        assert_eq!(
            budget.report()?.pending.body_bytes,
            u64::try_from(serde_json::to_vec(&message.body)?.len())?
        );
        Ok(())
    }
    #[test]
    fn pending_source_reads_messages_without_reacquiring_scope_facts() -> Result<()> {
        let (_dir, db, scope, message) = fixture()?;
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        db.transaction(|tx| {
            let facts = current_scope_facts_tx(tx, &scope)?;
            let pending = prepare_pending_queue_read_tx(tx, &scope, &budget)?;
            assert_eq!(pending.count, 1);
            assert_eq!(facts.state.as_ref().unwrap().pending, pending.count);
            // These facts were validated once on this same read view. Payload
            // acquisition must not decode another identity or State.
            tx.execute_batch(
                "ALTER TABLE agent_states RENAME TO pending_scope_state_forbidden;
                 ALTER TABLE agent_identities RENAME TO pending_scope_identity_forbidden;",
            )?;
            assert_eq!(pending.read_messages()?, vec![message.clone()]);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn metadata_observes_backlog_without_quota_and_corrupt_payload_stays_rejected() -> Result<()> {
        let (_dir, db, scope, message) = fixture()?;
        db.transaction(|tx| {
            tx.execute_batch("DROP INDEX idx_messages_agent_trusted_operator;")?;
            tx.execute(
                "UPDATE messages SET payload_json=?2 WHERE message_id=?1",
                params![message.id, "x".repeat(4096)],
            )?;
            Ok(())
        })?;
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits {
            pending_per_agent_bytes: 1,
            ..Default::default()
        })?;
        assert_eq!(db.bootstrap_pending_metadata(&scope, &budget)?.count, 1);
        for error in [
            db.transaction(|tx| pending_queue_inputs_and_charges_tx(tx, &scope, &budget))
                .err()
                .unwrap(),
            db.timers()
                .normalize_wakes_for_recovery_in_scope(&scope, &budget, message.created_at)
                .err()
                .unwrap(),
        ] {
            assert!(
                error.downcast_ref::<InputEvidenceBudgetError>().is_none(),
                "{error:#}"
            );
        }
        assert_eq!(budget.report()?.pending.count, 0);
        let status: String = db.connection()?.query_row(
            "SELECT status FROM queue_entries WHERE message_id=?1",
            [message.id],
            |r| r.get(0),
        )?;
        assert_eq!(status, "queued");
        Ok(())
    }
}
