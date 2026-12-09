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

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::StateMemoryLimits,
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
    use anyhow::Context;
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
    fn cold_pending_read_ignores_unselected_history_and_pending_bodies() -> Result<()> {
        let (_dir, db, scope, message) = fixture()?;
        db.transaction(|tx| {
            let mut history = message.clone();
            history.id = "unselected-history".into();
            history.message_seq = None;
            append_message_tx(tx, &history)?;
            // Raw corruption must reach the reader rather than the JSON index.
            tx.execute_batch("DROP INDEX idx_messages_agent_trusted_operator;")?;
            tx.execute(
                "UPDATE messages SET payload_json='not JSON'
                 WHERE message_id IN ('unselected-history',?1)",
                [&message.id],
            )?;
            Ok(())
        })?;
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        let inputs = db.transaction(|tx| bootstrap_pending_queue_tx(tx, &scope, &budget))?;
        assert_eq!(inputs.queue.selections().next().unwrap().id, message.id);
        assert!(inputs.queue.shared_messages().next().is_none());
        assert_eq!(inputs.metadata.count, 1);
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
    fn pending_queue_posture_does_not_read_message_table() -> Result<()> {
        let (_dir, db, scope, message) = fixture()?;
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        db.transaction(|tx| {
            tx.execute_batch("ALTER TABLE messages RENAME TO forbidden_message_reads;")?;
            let pending = prepare_pending_queue_read_tx(tx, &scope, &budget)?;
            assert_eq!(pending.count, 1);
            assert_eq!(pending.posture.pending, 1);
            assert!(pending.posture.has_queued);
            assert!(!pending.posture.has_interrupted);
            let queue = pending.read_queue()?;
            let head = queue.select(|_| true).expect("pending head");
            assert_eq!(head.selection.id, message.id);
            assert!(head.envelope().is_none());
            Ok(())
        })
    }

    #[test]
    fn pending_dispatch_order_survives_loss_of_message() -> Result<()> {
        let (_dir, db, scope, message) = fixture()?;
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        db.transaction(|tx| {
            let mut rejoin = message.clone();
            rejoin.id = crate::ids::message_id();
            rejoin.message_seq = None;
            rejoin.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
            let (rejoin, _) = append_message_tx(tx, &rejoin)?;
            let mut entry = QueueEntryRecord {
                message_id: rejoin.id.clone(),
                agent_id: scope.agent_id.clone(),
                priority: rejoin.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: rejoin.created_at,
                updated_at: rejoin.created_at,
            };
            upsert_queue_entry_tx(tx, &entry)?;
            tx.execute("DELETE FROM messages WHERE message_id=?1", [&rejoin.id])?;
            let (seq, task_rejoin): (Option<i64>, bool) = tx.query_row(
                "SELECT message_seq, task_rejoin FROM queue_dispatch_order
                 WHERE agent_id=?1 AND message_id=?2",
                params![scope.agent_id, rejoin.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(seq, rejoin.message_seq.map(i64::try_from).transpose()?);
            assert!(seq.is_some());
            assert!(task_rejoin);

            let mut queue = prepare_pending_queue_read_tx(tx, &scope, &budget)?.read_queue()?;
            let selections: Vec<_> = queue
                .selections()
                .map(|entry| (entry.id.as_str(), entry.task_rejoin))
                .collect();
            assert_eq!(
                selections,
                vec![(message.id.as_str(), false), (rejoin.id.as_str(), true)]
            );
            assert!(queue.pop_selected(&rejoin.id, true).is_none());
            assert_eq!(queue.len(), 2);
            assert!(queue.remove_by_id(&rejoin.id));

            entry.status = QueueEntryStatus::Quarantined;
            entry.updated_at += chrono::Duration::seconds(1);
            upsert_queue_entry_tx(tx, &entry)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM queue_dispatch_order WHERE message_id=?1)",
                [&rejoin.id],
                |row| row.get(0),
            )?;
            assert!(!exists);
            Ok(())
        })
    }

    #[test]
    fn selected_pending_source_proves_owner_before_payload() -> Result<()> {
        use crate::runtime_db::queue_source::{
            selected_pending_source_tx, PendingSourceFailure as Failure, PendingSourceRead as Read,
        };

        let (_dir, db, scope, message) = fixture()?;
        db.transaction(|tx| {
            let read = || selected_pending_source_tx(tx, &scope, &message.id);
            tx.execute(
                "UPDATE messages SET identity_incarnation=?2,input_evidence_revision=1
                 WHERE evidence_id=?1",
                params![message.id, scope.identity_incarnation],
            )?;
            assert!(matches!(read()?, Read::Verified(actual) if *actual.message == message));

            tx.execute_batch("DROP INDEX idx_messages_agent_trusted_operator;")?;
            tx.execute(
                "UPDATE messages SET payload_json='{' WHERE evidence_id=?1",
                [&message.id],
            )?;
            assert!(matches!(read()?, Read::Rejected(Failure::InvalidPayload, _)));

            tx.execute(
                "UPDATE messages SET identity_incarnation=2 WHERE evidence_id=?1",
                [&message.id],
            )?;
            assert!(matches!(
                read()?,
                Read::Rejected(Failure::IncarnationMismatch, _)
            ));

            tx.execute(
                "UPDATE messages SET agent_id='test-other-owner' WHERE evidence_id=?1",
                [&message.id],
            )?;
            assert!(matches!(read()?, Read::Rejected(Failure::AgentMismatch, _)));

            tx.execute(
                "UPDATE messages SET agent_id=?2,identity_incarnation=NULL,input_evidence_revision=NULL
                 WHERE evidence_id=?1",
                params![message.id, scope.agent_id],
            )?;
            assert!(matches!(
                read()?,
                Read::Rejected(Failure::OwnershipUnproven, _)
            ));

            tx.execute("DELETE FROM messages WHERE evidence_id=?1", [&message.id])?;
            assert!(matches!(read()?, Read::Rejected(Failure::Missing, _)));
            tx.execute(
                "INSERT INTO input_evidence_prune_tombstones
                    (agent_id,identity_incarnation,family,record_id,prune_revision)
                 VALUES (?1,?2,'message',?3,1)",
                params![scope.agent_id, scope.identity_incarnation, message.id],
            )?;
            assert!(matches!(read()?, Read::Rejected(Failure::Pruned, _)));
            Ok(())
        })
    }

    #[test]
    fn disposition_view_pages_filters_and_acks_without_source() -> Result<()> {
        use crate::runtime_db::queue_dispositions::append_queue_disposition_tx;
        use holon_client::wire::QueueDispositionsQuery;
        use holon_domain::{
            QueueDisposition::{DeadLettered, Degraded},
            QueueDispositionAuditEvent,
            QueueDispositionReason::{LinkedTargetMissing, SourceMissing},
            QueueDispositionSeverity::Warning,
        };

        let (_dir, db, scope, message) = fixture()?;
        // These are synthetic committed dispositions, not a simulation of Claim.
        db.transaction(|tx| {
            for (id, disposition, reason_code) in [
                ("older-dead", DeadLettered, SourceMissing),
                ("middle-degraded", Degraded, LinkedTargetMissing),
                ("newer-dead", DeadLettered, SourceMissing),
            ] {
                append_queue_disposition_tx(
                    tx,
                    &QueueDispositionAuditEvent {
                        agent_id: scope.agent_id.clone(),
                        identity_incarnation: scope.identity_incarnation,
                        message_id: id.into(),
                        original_kind: (disposition == Degraded)
                            .then_some(MessageKind::OperatorPrompt),
                        disposition,
                        reason_code,
                        severity: Warning,
                    },
                    message.created_at,
                    (disposition == Degraded).then_some("initial-attempt"),
                )?;
            }
            Ok(())
        })?;
        let page = |query| {
            db.queue_dispositions(&scope.agent_id, &query)?
                .context("missing disposition page")
        };
        let filtered = QueueDispositionsQuery {
            disposition: Some(DeadLettered),
            limit: Some(1),
            ..Default::default()
        };
        let first = page(filtered.clone())?;
        assert_eq!(first.entries.len(), 1);
        assert_eq!(first.entries[0].decision.message_id, "newer-dead");
        assert_eq!(first.counts.dead_lettered, 2);
        assert_eq!(first.counts.degraded, 1);
        let cursor = first.next_cursor.context("missing dead-letter cursor")?;
        let second = page(QueueDispositionsQuery {
            cursor: Some(cursor),
            ..filtered.clone()
        })?;
        assert_eq!(second.entries.len(), 1);
        assert_eq!(second.entries[0].decision.message_id, "older-dead");
        assert!(second.next_cursor.is_none());

        let ack = |id| {
            db.acknowledge_queue_dead_letter(
                &scope.agent_id,
                scope.identity_incarnation,
                id,
                message.created_at,
            )
        };
        assert!(!ack("middle-degraded")?);
        assert!(ack("newer-dead")?);
        let pending = page(filtered)?;
        assert_eq!(pending.entries[0].decision.message_id, "older-dead");
        assert!(pending.next_cursor.is_none());
        assert_eq!(pending.counts.unacknowledged_dead_letters, 1);
        assert_eq!(pending.counts.dead_lettered, 2);
        let history = page(QueueDispositionsQuery {
            include_acknowledged: true,
            ..Default::default()
        })?;
        assert_eq!(
            history
                .entries
                .iter()
                .map(|entry| entry.decision.message_id.as_str())
                .collect::<Vec<_>>(),
            ["newer-dead", "middle-degraded", "older-dead"]
        );
        assert!(history.entries[0].acknowledged_at.is_some());
        Ok(())
    }

    #[test]
    fn prepared_claim_rechecks_original_pending_source() -> Result<()> {
        use crate::runtime_db::queue_source::{selected_pending_source_tx, PendingSourceRead};

        let (_dir, db, scope, message) = fixture()?;
        let queue = db.queue_entries().latest(&message.id)?.unwrap();
        let assert_stale = |error: anyhow::Error| {
            let conflict = crate::runtime_db::retryable_state_transition_conflict(&error).unwrap();
            assert_eq!(conflict.domain(), "scheduler_claim_source");
            assert_eq!(conflict.record_id(), message.id);
        };
        db.transaction(|tx| {
            tx.execute(
                "UPDATE messages SET identity_incarnation=?2,input_evidence_revision=1
                 WHERE evidence_id=?1",
                params![message.id, scope.identity_incarnation],
            )?;
            tx.execute(
                "UPDATE queue_entries SET identity_incarnation=?2,current_read_revision=1
                 WHERE message_id=?1",
                params![message.id, scope.identity_incarnation],
            )?;
            let PendingSourceRead::Verified(claim_source) =
                selected_pending_source_tx(tx, &scope, &message.id)?
            else {
                panic!("expected verified pending source");
            };
            claim_source.validate_tx(tx, &scope, &queue)?;

            // Same content, state and timestamp: only the queue revision changed.
            tx.execute(
                "UPDATE queue_entries SET current_read_revision=current_read_revision+1
                 WHERE message_id=?1",
                [&message.id],
            )?;
            assert_stale(claim_source.validate_tx(tx, &scope, &queue).unwrap_err());
            let PendingSourceRead::Verified(claim_source) =
                selected_pending_source_tx(tx, &scope, &message.id)?
            else {
                panic!("expected verified pending source after revision changed");
            };
            tx.execute(
                "UPDATE queue_entries SET status='interrupted' WHERE message_id=?1",
                [&message.id],
            )?;
            assert_stale(claim_source.validate_tx(tx, &scope, &queue).unwrap_err());
            tx.execute(
                "UPDATE queue_entries SET status='queued' WHERE message_id=?1",
                [&message.id],
            )?;
            claim_source.validate_tx(tx, &scope, &queue)?;
            // Same serialized envelope: changing only its publication is stale.
            tx.execute(
                "UPDATE messages SET input_evidence_revision=input_evidence_revision+1
                 WHERE evidence_id=?1",
                [&message.id],
            )?;
            assert_stale(claim_source.validate_tx(tx, &scope, &queue).unwrap_err());
            tx.execute("DELETE FROM messages WHERE evidence_id=?1", [&message.id])?;
            assert_stale(claim_source.validate_tx(tx, &scope, &queue).unwrap_err());
            Ok(())
        })
    }

    #[test]
    fn prepared_claim_rechecks_link_tombstone_in_its_own_scope() -> Result<()> {
        use crate::runtime_db::queue_source::{selected_pending_source_tx, PendingSourceRead};

        let (_dir, db, scope, mut message) = fixture()?;
        let queue = db.queue_entries().latest(&message.id)?.unwrap();
        let work_id = "missing-work";
        message.work_item_id = Some(work_id.into());
        let payload = serde_json::to_string(&message)?;
        let hash = holon_storage::evidence::content_hash(&payload);
        db.transaction(|tx| {
            tx.execute(
                "UPDATE messages SET identity_incarnation=?2,input_evidence_revision=1,
                     payload_json=?3,content_hash=?4 WHERE evidence_id=?1",
                params![message.id, scope.identity_incarnation, payload, hash],
            )?;
            let PendingSourceRead::Verified(claim_source) =
                selected_pending_source_tx(tx, &scope, &message.id)?
            else {
                panic!("expected verified source with a missing Work link");
            };
            let prune = |incarnation| {
                tx.execute(
                    "INSERT INTO work_prune_tombstones
                         (agent_id,identity_incarnation,family,record_id,prune_revision)
                     VALUES (?1,?2,'work',?3,1)",
                    params![scope.agent_id, incarnation, work_id],
                )
            };

            prune(scope.identity_incarnation + 1)?;
            claim_source.validate_tx(tx, &scope, &queue)?;

            prune(scope.identity_incarnation)?;
            let error = claim_source.validate_tx(tx, &scope, &queue).unwrap_err();
            let conflict = crate::runtime_db::retryable_state_transition_conflict(&error).unwrap();
            assert_eq!(conflict.domain(), "scheduler_claim_source");
            assert_eq!(conflict.record_id(), message.id);
            Ok(())
        })
    }

    #[test]
    fn rejected_source_commit_is_atomic_and_idempotent() -> Result<()> {
        use crate::runtime_db::queue_source::{
            selected_pending_source_tx, PendingSourceFailure, PendingSourceRead,
        };

        let (_dir, db, scope, message) = fixture()?;
        db.transaction(|tx| {
            tx.execute(
                "UPDATE queue_entries SET identity_incarnation=?2,current_read_revision=1
                 WHERE message_id=?1",
                params![message.id, scope.identity_incarnation],
            )?;
            tx.execute(
                "UPDATE messages SET agent_id='test-foreign-agent' WHERE evidence_id=?1",
                [&message.id],
            )?;
            Ok(())
        })?;
        let PendingSourceRead::Rejected(reason, version) =
            db.selected_pending_source(&scope, &message.id)?
        else {
            anyhow::bail!("expected rejected source");
        };
        assert_eq!(reason, PendingSourceFailure::AgentMismatch);
        let commit = || {
            db.quarantine_rejected_pending_source(
                &scope,
                &message.id,
                &version,
                reason,
                message.created_at,
            )
        };
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER reject_disposition BEFORE INSERT ON queue_message_dispositions
                 BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END;",
            )?;
            Ok(())
        })?;
        assert!(commit().is_err());
        assert!(!db.rejected_pending_source_quarantine_committed(&scope, &message.id, reason)?);
        db.transaction(|tx| {
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM audit_events WHERE kind='queue.message_dead_lettered'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0);
            assert!(matches!(
                selected_pending_source_tx(tx, &scope, &message.id)?,
                PendingSourceRead::Rejected(PendingSourceFailure::AgentMismatch, _)
            ));
            tx.execute_batch("DROP TRIGGER reject_disposition;")?;
            Ok(())
        })?;
        assert!(commit()?);
        assert!(db.rejected_pending_source_quarantine_committed(&scope, &message.id, reason)?);
        assert!(!commit()?);
        db.transaction(|tx| {
            let status: String = tx.query_row(
                "SELECT status FROM queue_entries WHERE message_id=?1",
                [&message.id],
                |row| row.get(0),
            )?;
            assert_eq!(status, "quarantined");
            let (count, payload): (i64, String) = tx.query_row(
                "SELECT COUNT(*),d.payload_json FROM queue_message_dispositions d
                 JOIN audit_events e ON e.audit_event_id=d.audit_event_id AND e.event_seq=d.event_seq
                 WHERE e.kind='queue.message_dead_lettered'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(count, 1);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&payload)?,
                serde_json::json!({
                    "agent_id": scope.agent_id,
                    "identity_incarnation": scope.identity_incarnation,
                    "message_id": message.id,
                    "disposition": "dead_lettered",
                    "reason_code": "source_agent_mismatch",
                    "severity": "security",
                })
            );
            Ok(())
        })?;

        let query = holon_client::wire::QueueDispositionsQuery::default();
        let read = |query: &holon_client::wire::QueueDispositionsQuery| {
            db.queue_dispositions(&scope.agent_id, query)?
                .context("current agent has no disposition page")
        };
        let visible = read(&query)?;
        assert_eq!(visible.counts.unacknowledged_dead_letters, 1);
        assert_eq!(visible.entries[0].decision.message_id, message.id);
        assert!(visible.entries[0].acknowledged_at.is_none());
        let ack = |incarnation, now| {
            db.acknowledge_queue_dead_letter(&scope.agent_id, incarnation, &message.id, now)
        };
        let other_incarnation = scope.identity_incarnation + 1;
        assert!(!ack(other_incarnation, message.created_at)?);
        assert!(db
            .queue_dispositions(
                &scope.agent_id,
                &holon_client::wire::QueueDispositionsQuery {
                    cursor: Some(format!("{other_incarnation}:1")),
                    ..Default::default()
                },
            )?
            .is_none());
        assert!(ack(scope.identity_incarnation, message.created_at)?);
        assert!(ack(
            scope.identity_incarnation,
            message.created_at + chrono::Duration::seconds(1)
        )?);
        let hidden = read(&query)?;
        assert_eq!(hidden.counts.dead_lettered, 1);
        assert_eq!(hidden.counts.unacknowledged_dead_letters, 0);
        assert!(hidden.entries.is_empty());
        let history = read(&holon_client::wire::QueueDispositionsQuery {
            include_acknowledged: true,
            ..query
        })?;
        assert_eq!(history.entries.len(), 1);
        assert_eq!(
            history.entries[0]
                .acknowledged_at
                .map(|at| at.timestamp_millis()),
            Some(message.created_at.timestamp_millis())
        );
        assert!(db.rejected_pending_source_quarantine_committed(&scope, &message.id, reason)?);
        Ok(())
    }

    #[test]
    fn pending_metadata_and_timer_recovery_do_not_read_unrelated_source() -> Result<()> {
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
        assert_eq!(
            db.transaction(|tx| bootstrap_pending_queue_tx(tx, &scope, &budget))?
                .metadata
                .count,
            1
        );
        let result = db.timers().normalize_wakes_for_recovery_in_scope(
            &scope,
            &budget,
            message.created_at,
        )?;
        assert!(result.result.dropped_message_ids.is_empty());
        let status: String = db.connection()?.query_row(
            "SELECT status FROM queue_entries WHERE message_id=?1",
            [message.id],
            |r| r.get(0),
        )?;
        assert_eq!(status, "queued");
        Ok(())
    }
}
