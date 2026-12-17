use super::*;
use crate::{
    domain::execution_protocol::{ExecutionProtocolCommand, InterruptExecution},
    provider::StubProvider,
    runtime::{
        resident_input_evidence::InputEvidenceScope,
        scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor},
    },
    runtime_db::{
        context_inputs::ContextDurableRead,
        dispatch_memory::DispatchMemoryError,
        input_mutation_receipts::ReceiptError,
        transitions::{
            ExecutionProtocolTransition, PreparedQueueTransition, QueueMutation, QueueOperation,
            QueueTransitionCommand,
            BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE,
        },
        PersistenceCertainty, RuntimeStateTransitionConflict,
    },
    runtime_error::{describe_runtime_error, RuntimeErrorDomain},
    types::{
        AgentIdentityRecord, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        QueueEntryRecord, QueueEntryStatus, TurnTerminalKind, TurnTerminalRecord,
        TurnTerminalSummary, WorkItemExecutionBinding, WorkItemPlanStatus,
    },
};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

struct BootstrapInactiveQueueFixture {
    _home: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    runtime: RuntimeHandle,
    source: MessageEnvelope,
    turn_id: String,
    turn_index: u64,
    activation_id: String,
}

impl BootstrapInactiveQueueFixture {
    async fn new() -> Result<Self> {
        let home = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let initial = RuntimeHandle::new(
            "default",
            home.path().to_owned(),
            workspace.path().to_owned(),
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::runtime::tests::support::context_config(),
        )?;
        initial
            .storage()
            .enable_event_bus(crate::storage::EventBus::new(64))?;
        let work = initial
            .create_work_item(
                "bootstrap inactive queue work".into(),
                Some(WorkItemPlanStatus::Ready),
                Some("verify inactive-queue memory binding validation".into()),
                Vec::new(),
            )
            .await?;
        initial.pick_work_item(work.id.clone()).await?;
        let source = initial
            .enqueue(MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("bootstrap-fixture".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "interrupted dispatch message".into(),
                },
            ))
            .await?;
        let RunLoopPoll::Message(scheduled) =
            SchedulerDecisionExecutor::new(&initial).poll().await?
        else {
            anyhow::bail!("fixture message was not claimed");
        };
        initial
            .begin_dispatch_turn(
                &scheduled.message,
                None,
                None,
                scheduled
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                &scheduled.dispatch_plan.prior_closure,
            )
            .await?;
        let started_state = initial.agent_state().await?;
        let turn_id = started_state
            .current_turn_id
            .clone()
            .context("started turn_id missing")?;
        let turn_index = started_state.turn_index;
        let activation_id = started_state
            .current_execution_binding
            .as_ref()
            .and_then(|binding| binding.activation_id.clone())
            .context("started activation_id missing")?;
        drop(initial);

        // Reopen a fresh RuntimeHandle (clears physical current_run_id during
        // constructor normalization while keeping the interrupted execution binding).
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_owned(),
            workspace.path().to_owned(),
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::runtime::tests::support::context_config(),
        )?;
        runtime
            .storage()
            .enable_event_bus(crate::storage::EventBus::new(64))?;
        let recovered_state = runtime.agent_state().await?;
        assert!(recovered_state.current_run_id.is_none());
        assert_eq!(recovered_state.turn_index, turn_index);
        assert_eq!(
            recovered_state.current_turn_id.as_deref(),
            Some(turn_id.as_str())
        );
        assert_eq!(
            recovered_state
                .current_execution_binding
                .as_ref()
                .and_then(|b| b.activation_id.as_deref()),
            Some(activation_id.as_str())
        );

        Ok(Self {
            _home: home,
            _workspace: workspace,
            runtime,
            source,
            turn_id,
            turn_index,
            activation_id,
        })
    }

    fn scope(&self) -> InputEvidenceScope {
        InputEvidenceScope {
            agent_id: "default".into(),
            identity_incarnation: self.runtime.instance_incarnation(),
        }
    }

    fn interrupted_queue_transition(
        &self,
        reason: &str,
        expected: QueueEntryRecord,
        updated_at: chrono::DateTime<Utc>,
        audit_event: AuditEvent,
    ) -> Result<PreparedQueueTransition> {
        let mut record = expected.clone();
        record.status = QueueEntryStatus::Interrupted;
        record.updated_at = updated_at;
        let mut prepared = PreparedQueueTransition::new(QueueTransitionCommand {
            agent_id: "default".into(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::CompareAndSet { expected, record },
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: vec![audit_event],
            notify_scheduler: true,
            fault: None,
            brief_evidence: Vec::new(),
        });
        prepared.execution_protocol = ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::Interrupt(InterruptExecution {
                attempt_id: self.activation_id.clone(),
                outcome_id: format!("outcome:interrupted:{}", self.activation_id),
                reason: reason.into(),
                interrupted_at: updated_at.to_rfc3339(),
            })],
        };
        Ok(prepared)
    }

    fn interrupted_audit_event(&self) -> AuditEvent {
        AuditEvent::legacy(
            "scheduler_bootstrap_claim_recovered",
            serde_json::json!({
                "agent_id": "default",
                "message_id": self.source.id,
                "activation_id": self.activation_id,
                "queue_status": QueueEntryStatus::Interrupted,
                "recovery_outcome": "attempt_interrupted_for_reentry",
                "provenance": "bootstrap_reconciliation",
            }),
        )
    }

    async fn commit_interruption(&self, nonce: &str, reason: &str) -> Result<TransitionCommit> {
        let expected = self
            .runtime
            .runtime_db()
            .queue_entries()
            .latest(&self.source.id)?
            .context("dequeued entry missing")?;
        assert_eq!(expected.status, QueueEntryStatus::Dequeued);
        let prepared = self.interrupted_queue_transition(
            reason,
            expected,
            self.runtime.now(),
            self.interrupted_audit_event(),
        )?;
        let mut guard = self.runtime.begin_mutation().await?;
        let commit = guard.commit_prepared_queue(nonce.into(), prepared).await?;
        drop(guard);
        self.runtime.apply_transition_commit(commit.clone()).await;
        Ok(commit)
    }

    fn checkpoint_state(&self) -> Result<String> {
        self.runtime.runtime_db().transaction(|tx| {
            tx.query_row(
                "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND identity_incarnation=?2 AND turn_id=?3",
                rusqlite::params!["default", self.scope().identity_incarnation, &self.turn_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
    }

    fn episode_receipt_count(&self) -> Result<usize> {
        self.runtime.runtime_db().transaction(|tx| {
            tx.query_row(
                "SELECT COUNT(*) FROM episode_memory_results WHERE agent_id=?1 AND identity_incarnation=?2 AND turn_id=?3",
                rusqlite::params!["default", self.scope().identity_incarnation, &self.turn_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
    }

    fn queue_status(&self, message_id: &str) -> Result<QueueEntryStatus> {
        Ok(self
            .runtime
            .runtime_db()
            .queue_entries()
            .latest(message_id)?
            .context("queue entry missing")?
            .status)
    }

    fn receipt_count(&self, nonce: &str) -> Result<usize> {
        self.runtime.runtime_db().transaction(|tx| {
            tx.query_row(
                "SELECT COUNT(*) FROM input_mutation_receipts WHERE command_nonce=?1",
                [nonce],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
    }
}

fn rewrite_agent_state_in_db(
    db: &crate::runtime_db::RuntimeDb,
    agent_id: &str,
    mut mutate: impl FnMut(&mut AgentState),
) -> Result<()> {
    db.transaction(|tx| {
        let payload: String = tx.query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id=?1",
            [agent_id],
            |row| row.get(0),
        )?;
        let mut state: AgentState = serde_json::from_str(&payload)?;
        mutate(&mut state);
        let status = serde_json::to_value(&state.status)?
            .as_str()
            .context("status string")?
            .to_owned();
        let next_payload = serde_json::to_string(&state)?;
        tx.execute(
            "UPDATE agent_states SET status=?2, turn_index=?3, current_run_id=?4, payload_json=?5 WHERE agent_id=?1",
            rusqlite::params![
                agent_id,
                status,
                i64::try_from(state.turn_index)?,
                state.current_run_id,
                next_payload
            ],
        )?;
        Ok(())
    })
}

fn assert_retryable_binding_conflict(error: &anyhow::Error, expected_turn_id: &str) {
    let conflict = error
        .chain()
        .find_map(|source| source.downcast_ref::<RuntimeStateTransitionConflict>())
        .unwrap_or_else(|| panic!("expected RuntimeStateTransitionConflict, got: {error:#}"));
    assert_eq!(
        conflict.domain(),
        BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE
    );
    assert_eq!(conflict.record_id(), expected_turn_id);
    assert_eq!(conflict.code(), "revision_conflict");
    assert!(conflict.retryable());

    let descriptor = describe_runtime_error(error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Conflict);
    assert_eq!(descriptor.code, "revision_conflict");
    assert!(descriptor.retryable);
    assert_eq!(
        descriptor
            .safe_context
            .get("record_type")
            .map(String::as_str),
        Some(BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE)
    );
    assert_eq!(
        crate::runtime_db::persistence_certainty(error),
        Some(PersistenceCertainty::DefinitelyNotCommitted)
    );
}

#[tokio::test]
async fn bootstrap_inactive_queue_allows_equivalent_json_pending_drift_new_message_and_unrelated_field(
) -> Result<()> {
    Box::pin(async {
        // 1. Equivalent JSON (different formatting / key ordering).
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    |db, scope| {
                        db.transaction(|tx| {
                            let payload: String = tx.query_row(
                                "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                                [&scope.agent_id],
                                |row| row.get(0),
                            )?;
                            let value: serde_json::Value = serde_json::from_str(&payload)?;
                            let pretty = serde_json::to_string_pretty(&value)?;
                            assert_ne!(pretty, payload);
                            tx.execute(
                                "UPDATE agent_states SET payload_json=?2 WHERE agent_id=?1",
                                rusqlite::params![&scope.agent_id, pretty],
                            )?;
                            Ok(())
                        })
                    },
                )));
            let commit = f
                .commit_interruption("inactive-equiv-json", "bootstrap_equiv_json")
                .await?;
            assert!(commit.applied);
            assert_eq!(f.queue_status(&f.source.id)?, QueueEntryStatus::Interrupted);
            assert_eq!(f.checkpoint_state()?, "done");
            assert_eq!(f.episode_receipt_count()?, 1);
        }

        // 2. Pending projection drift only.
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    |db, scope| {
                        rewrite_agent_state_in_db(db, &scope.agent_id, |state| {
                            state.pending = 42;
                        })
                    },
                )));
            let commit = f
                .commit_interruption("inactive-pending-drift", "bootstrap_pending_drift")
                .await?;
            assert!(commit.applied);
            assert_eq!(f.queue_status(&f.source.id)?, QueueEntryStatus::Interrupted);
            assert_eq!(f.checkpoint_state()?, "done");
            assert_eq!(f.episode_receipt_count()?, 1);
            // Interrupted entry counts as 1 pending replayable entry (not stale 42).
            assert_eq!(f.runtime.agent_state().await?.pending, 1);
        }

        // 3. Real new message enqueued before commit; new message preserved.
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            let new_message = MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("concurrent-sender".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "fresh queued backlog message".into(),
                },
            );
            let new_message_id = new_message.id.clone();
            let hook_msg = new_message.clone();
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    move |db, scope| {
                        db.transaction(|tx| {
                            crate::runtime_db::evidence::append_message_tx(tx, &hook_msg)?;
                            crate::runtime_db::repositories::upsert_queue_entry_tx(
                                tx,
                                &QueueEntryRecord {
                                    message_id: hook_msg.id.clone(),
                                    agent_id: scope.agent_id.clone(),
                                    priority: hook_msg.priority.clone(),
                                    status: QueueEntryStatus::Queued,
                                    created_at: hook_msg.created_at,
                                    updated_at: hook_msg.created_at,
                                },
                            )?;
                            Ok(())
                        })
                    },
                )));
            let commit = f
                .commit_interruption("inactive-new-message", "bootstrap_new_message")
                .await?;
            assert!(commit.applied);
            assert_eq!(f.queue_status(&f.source.id)?, QueueEntryStatus::Interrupted);
            assert_eq!(f.queue_status(&new_message_id)?, QueueEntryStatus::Queued);
            assert_eq!(f.checkpoint_state()?, "done");
            assert_eq!(f.episode_receipt_count()?, 1);
            let final_state = f.runtime.agent_state().await?;
            // Both the interrupted replay entry and the newly enqueued backlog entry are pending.
            assert_eq!(final_state.pending, 2);
        }

        // 4. Unrelated business field updated before commit; latest field preserved.
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            let updated_brief_at = Utc::now();
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    move |db, scope| {
                        rewrite_agent_state_in_db(db, &scope.agent_id, |state| {
                            state.last_brief_at = Some(updated_brief_at);
                            state.last_runtime_failure =
                                Some(crate::types::RuntimeFailureSummary {
                                    occurred_at: updated_brief_at,
                                    summary: "preserved unrelated failure note".into(),
                                    phase: crate::types::RuntimeFailurePhase::RuntimeTurn,
                                    detail_hint: None,
                                    failure_artifact: None,
                                    daemon_pid: None,
                                });
                        })
                    },
                )));
            let commit = f
                .commit_interruption("inactive-unrelated-field", "bootstrap_unrelated_field")
                .await?;
            assert!(commit.applied);
            assert_eq!(f.queue_status(&f.source.id)?, QueueEntryStatus::Interrupted);
            assert_eq!(f.checkpoint_state()?, "done");
            assert_eq!(f.episode_receipt_count()?, 1);
            let persisted = f
                .runtime
                .runtime_db()
                .agent_states()
                .latest("default")?
                .context("persisted state missing")?;
            assert_eq!(persisted.last_brief_at, Some(updated_brief_at));
            assert_eq!(
                persisted
                    .last_runtime_failure
                    .as_ref()
                    .map(|summary| summary.summary.as_str()),
                Some("preserved unrelated failure note")
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn bootstrap_inactive_queue_preserves_original_queue_cas() -> Result<()> {
    Box::pin(async {
        let f = BootstrapInactiveQueueFixture::new().await?;
        let source_id = f.source.id.clone();
        f.runtime
            .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                move |db, _scope| {
                    db.transaction(|tx| {
                        let mut entry = db
                            .queue_entries()
                            .latest(&source_id)?
                            .context("entry missing")?;
                        entry.status = QueueEntryStatus::Processed;
                        crate::runtime_db::repositories::upsert_queue_entry_tx(tx, &entry)?;
                        Ok(())
                    })
                },
            )));
        let commit = f
            .commit_interruption("inactive-queue-cas", "bootstrap_queue_cas")
            .await?;
        // Original queue CAS returns no-op on status mismatch: queue entry
        // stays Processed, no queue write or bootstrap claim audit is emitted.
        assert_eq!(f.queue_status(&f.source.id)?, QueueEntryStatus::Processed);
        assert!(commit.effects.queued_messages.is_empty());
        assert!(commit.effects.current_queue_write_ids.is_empty());
        assert!(commit.effects.execution_protocol.is_none());
        assert!(commit
            .effects
            .audit_events
            .iter()
            .all(|ack| ack.kind != "scheduler_bootstrap_claim_recovered"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn bootstrap_inactive_queue_rejects_same_index_binding_swap_run_and_turn_advancement(
) -> Result<()> {
    Box::pin(async {
        #[derive(Clone, Copy)]
        enum MutationCase {
            SameIndexSwapTurnAndAttempt,
            SameIndexSwapActivationOnly,
            RunAdvanced,
            TurnAdvanced,
            BindingCleared,
        }

        for (label, case) in [
            (
                "same_index_swap_turn",
                MutationCase::SameIndexSwapTurnAndAttempt,
            ),
            (
                "same_index_swap_activation",
                MutationCase::SameIndexSwapActivationOnly,
            ),
            ("run_advanced", MutationCase::RunAdvanced),
            ("turn_advanced", MutationCase::TurnAdvanced),
            ("binding_cleared", MutationCase::BindingCleared),
        ] {
            let f = BootstrapInactiveQueueFixture::new().await?;
            let turn_index = f.turn_index;
            let orig_turn = f.turn_id.clone();
            let orig_source = f.source.id.clone();
            let hook_calls = Arc::new(AtomicUsize::new(0));
            let calls_ref = hook_calls.clone();
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    move |db, scope| {
                        calls_ref.fetch_add(1, Ordering::SeqCst);
                        rewrite_agent_state_in_db(db, &scope.agent_id, |state| match case {
                            MutationCase::SameIndexSwapTurnAndAttempt => {
                                state.turn_index = turn_index;
                                state.current_run_id = None;
                                state.current_turn_id = Some("turn:swapped-same-index".into());
                                state.current_execution_binding = Some(WorkItemExecutionBinding {
                                    activation_id: Some("attempt:swapped-same-index".into()),
                                    admission_provenance: None,
                                    source_message_id: "msg:swapped-same-index".into(),
                                    turn_id: "turn:swapped-same-index".into(),
                                    owner: None,
                                    work_item_id: None,
                                    claimed_work_revision: None,
                                });
                            }
                            MutationCase::SameIndexSwapActivationOnly => {
                                state.turn_index = turn_index;
                                state.current_run_id = None;
                                state.current_turn_id = Some(orig_turn.clone());
                                state.current_execution_binding = Some(WorkItemExecutionBinding {
                                    activation_id: Some("attempt:swapped-only".into()),
                                    admission_provenance: None,
                                    source_message_id: orig_source.clone(),
                                    turn_id: orig_turn.clone(),
                                    owner: None,
                                    work_item_id: None,
                                    claimed_work_revision: None,
                                });
                            }
                            MutationCase::RunAdvanced => {
                                state.current_run_id = Some("run:concurrent-live".into());
                            }
                            MutationCase::TurnAdvanced => {
                                state.turn_index = turn_index + 1;
                                state.current_run_id = None;
                                state.current_turn_id = Some("turn:next-turn".into());
                                state.current_execution_binding = Some(WorkItemExecutionBinding {
                                    activation_id: Some("attempt:next-turn".into()),
                                    admission_provenance: None,
                                    source_message_id: "msg:next-turn".into(),
                                    turn_id: "turn:next-turn".into(),
                                    owner: None,
                                    work_item_id: None,
                                    claimed_work_revision: None,
                                });
                            }
                            MutationCase::BindingCleared => {
                                state.current_execution_binding = None;
                            }
                        })
                    },
                )));
            let nonce = format!("inactive-conflict-{label}");
            let err = f
                .commit_interruption(&nonce, "bootstrap_conflict_case")
                .await
                .expect_err(label);
            assert_eq!(hook_calls.load(Ordering::SeqCst), 1, "{label}");
            assert_retryable_binding_conflict(&err, &f.turn_id);
            assert_eq!(
                f.queue_status(&f.source.id)?,
                QueueEntryStatus::Dequeued,
                "{label}: stale candidate must not mutate queue"
            );
            assert_eq!(
                f.checkpoint_state()?,
                "started",
                "{label}: stale candidate must not finalize memory"
            );
            assert_eq!(
                f.episode_receipt_count()?,
                0,
                "{label}: stale candidate must not write episode memory"
            );
            assert_eq!(
                f.receipt_count(&nonce)?,
                0,
                "{label}: stale candidate must not persist input receipt"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn bootstrap_inactive_queue_replays_matched_committed_receipt_after_binding_advances(
) -> Result<()> {
    Box::pin(async {
        let f = BootstrapInactiveQueueFixture::new().await?;
        let expected_entry = f
            .runtime
            .runtime_db()
            .queue_entries()
            .latest(&f.source.id)?
            .context("dequeued entry missing")?;
        let nonce = "inactive-receipt-replay";
        let prepared_at = f.runtime.now();
        let audit_event = f.interrupted_audit_event();
        let original_prepared = crate::runtime_db::transitions::PreparedInputTransition::queue(
            f.scope(),
            nonce.into(),
            prepared_at,
            f.interrupted_queue_transition(
                "bootstrap_idempotent",
                expected_entry.clone(),
                prepared_at,
                audit_event.clone(),
            )?,
        )?;

        // First commit succeeds and writes queue + memory + receipt.
        let (first_commit, _result) = {
            let mut guard = f.runtime.begin_mutation().await?;
            guard
                .commit_prepared_input_with_result(original_prepared)
                .await?
        };
        assert!(first_commit.applied);
        f.runtime.apply_transition_commit(first_commit).await;
        assert_eq!(f.queue_status(&f.source.id)?, QueueEntryStatus::Interrupted);
        assert_eq!(f.checkpoint_state()?, "done");
        assert_eq!(f.episode_receipt_count()?, 1);
        assert_eq!(f.receipt_count(nonce)?, 1);

        // Advance canonical binding via a real later dispatch (turn_index = 2,
        // live current_run_id, new current_turn_id and current_execution_binding).
        let later_message = f
            .runtime
            .enqueue(MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("later-dispatch".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "later message after receipt commit".into(),
                },
            ))
            .await?;
        let RunLoopPoll::Message(later_scheduled) =
            SchedulerDecisionExecutor::new(&f.runtime).poll().await?
        else {
            anyhow::bail!("later message was not claimed");
        };
        assert_eq!(later_scheduled.message.id, later_message.id);
        f.runtime
            .begin_dispatch_turn(
                &later_scheduled.message,
                None,
                None,
                later_scheduled
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                &later_scheduled.dispatch_plan.prior_closure,
            )
            .await?;
        let advanced_state = f.runtime.agent_state().await?;
        assert!(advanced_state.current_run_id.is_some());
        assert_eq!(advanced_state.turn_index, f.turn_index + 1);
        assert_ne!(
            advanced_state.current_turn_id.as_deref(),
            Some(f.turn_id.as_str())
        );

        // Replaying the exact same command with the same nonce restores the
        // matched receipt idempotently even after the execution binding advanced.
        let replay_prepared = crate::runtime_db::transitions::PreparedInputTransition::queue(
            f.scope(),
            nonce.into(),
            prepared_at,
            f.interrupted_queue_transition(
                "bootstrap_idempotent",
                expected_entry.clone(),
                prepared_at,
                audit_event.clone(),
            )?,
        )?;
        let (replay_commit, _replay_result) = {
            let mut guard = f.runtime.begin_mutation().await?;
            guard
                .commit_prepared_input_with_result(replay_prepared)
                .await?
        };
        assert!(replay_commit.applied);
        assert_eq!(f.checkpoint_state()?, "done");
        assert_eq!(f.episode_receipt_count()?, 1);
        assert_eq!(f.receipt_count(nonce)?, 1);

        // Direct DB replay with the transient inactive-queue binding guard
        // attached still hits receipt lookup first and replays idempotently.
        let restored = f.runtime.attach_dispatch_memory_with_binding(
            crate::runtime_db::transitions::PreparedInputTransition::queue(
                f.scope(),
                nonce.into(),
                prepared_at,
                f.interrupted_queue_transition(
                    "bootstrap_idempotent",
                    expected_entry.clone(),
                    prepared_at,
                    audit_event.clone(),
                )?,
            )?,
            |_tx, _prepared| anyhow::bail!("matched receipt must restore before binding lookup"),
        )?;
        let restored_with_guard = restored.with_inactive_queue_execution_binding(
            crate::runtime_db::transitions::InactiveQueueExecutionBinding {
                scope: f.scope(),
                turn_index: f.turn_index,
                turn_id: f.turn_id.clone(),
                source_message_id: f.source.id.clone(),
                activation_id: f.activation_id.clone(),
            },
        );
        let execution = f
            .runtime
            .runtime_db()
            .transitions_in_scope(&f.scope())
            .commit_prepared_transition(&restored_with_guard)?;
        assert!(matches!(
            execution,
            crate::runtime_db::transitions::InputMutationExecution::Replayed { .. }
        ));

        // Receipt matching must not be loosened: a mutated command body with
        // the same nonce is still rejected as CommandConflict.
        let mut altered_transition = f.interrupted_queue_transition(
            "bootstrap_idempotent",
            expected_entry,
            prepared_at,
            audit_event,
        )?;
        altered_transition.command.audit_events.clear();
        let altered_prepared = crate::runtime_db::transitions::PreparedInputTransition::queue(
            f.scope(),
            nonce.into(),
            prepared_at,
            altered_transition,
        )?;
        let conflict = {
            let mut guard = f.runtime.begin_mutation().await?;
            guard
                .commit_prepared_input_with_result(altered_prepared)
                .await
                .unwrap_err()
        };
        assert!(
            matches!(
                conflict.downcast_ref::<ReceiptError>(),
                Some(ReceiptError::CommandConflict)
            ),
            "expected ReceiptError::CommandConflict, got: {conflict:#}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn bootstrap_inactive_queue_non_retryable_failure_matrix_and_normal_path_regression(
) -> Result<()> {
    Box::pin(async {
        let assert_non_retryable = |label: &str, error: &anyhow::Error| {
            let descriptor = describe_runtime_error(error);
            assert!(
                !descriptor.retryable,
                "{label}: expected retryable=false, got descriptor={descriptor:?}, error={error:#}"
            );
            assert!(
                error
                    .chain()
                    .find_map(|s| s.downcast_ref::<RuntimeStateTransitionConflict>())
                    .is_none(),
                "{label}: must not be classified as RuntimeStateTransitionConflict: {error:#}"
            );
        };

        // 1. Missing agent_states row (缺行).
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    |db, scope| {
                        db.transaction(|tx| {
                            tx.execute(
                                "DELETE FROM agent_states WHERE agent_id=?1",
                                [&scope.agent_id],
                            )?;
                            Ok(())
                        })
                    },
                )));
            let err = f
                .commit_interruption("non-retryable-missing-row", "missing_row")
                .await
                .unwrap_err();
            assert_non_retryable("missing_row", &err);
        }

        // 2. Corrupt JSON payload (损坏).
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    |db, scope| {
                        db.transaction(|tx| {
                            tx.execute(
                                "UPDATE agent_states SET payload_json='{corrupt' WHERE agent_id=?1",
                                [&scope.agent_id],
                            )?;
                            Ok(())
                        })
                    },
                )));
            let err = f
                .commit_interruption("non-retryable-corrupt-json", "corrupt_json")
                .await
                .unwrap_err();
            assert_non_retryable("corrupt_json", &err);
        }

        // 3. Column vs payload disagreement (损坏).
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    |db, scope| {
                        db.transaction(|tx| {
                            tx.execute(
                                "UPDATE agent_states SET turn_index=999 WHERE agent_id=?1",
                                [&scope.agent_id],
                            )?;
                            Ok(())
                        })
                    },
                )));
            let err = f
                .commit_interruption("non-retryable-col-mismatch", "col_mismatch")
                .await
                .unwrap_err();
            assert_non_retryable("col_mismatch", &err);
        }

        // 4. Cross-incarnation (异代).
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    |db, scope| {
                        db.transaction(|tx| {
                            let payload: String = tx.query_row(
                                "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                                [&scope.agent_id],
                                |row| row.get(0),
                            )?;
                            let mut identity: AgentIdentityRecord =
                                serde_json::from_str(&payload)?;
                            identity.incarnation += 1;
                            tx.execute(
                                "UPDATE agent_identities SET payload_json=?2 WHERE agent_id=?1",
                                rusqlite::params![
                                    &scope.agent_id,
                                    serde_json::to_string(&identity)?
                                ],
                            )?;
                            Ok(())
                        })
                    },
                )));
            let err = f
                .commit_interruption("non-retryable-cross-incarnation", "cross_incarnation")
                .await
                .unwrap_err();
            assert_non_retryable("cross_incarnation", &err);
        }

        // 5. Illegal bindings (非法绑定).
        #[derive(Clone, Copy)]
        enum IllegalBindingCase {
            TurnIdDisagreesWithBinding,
            BindingWithoutCurrentTurnId,
            BlankActivationId,
            SameIndexMissingActivationId,
            RegressedTurnIndex,
        }
        for (label, case) in [
            (
                "turn_id_disagrees_with_binding",
                IllegalBindingCase::TurnIdDisagreesWithBinding,
            ),
            (
                "binding_without_current_turn_id",
                IllegalBindingCase::BindingWithoutCurrentTurnId,
            ),
            ("blank_activation_id", IllegalBindingCase::BlankActivationId),
            (
                "same_index_missing_activation_id",
                IllegalBindingCase::SameIndexMissingActivationId,
            ),
            ("regressed_turn_index", IllegalBindingCase::RegressedTurnIndex),
        ] {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    move |db, scope| {
                        rewrite_agent_state_in_db(db, &scope.agent_id, |state| match case {
                            IllegalBindingCase::TurnIdDisagreesWithBinding => {
                                state.current_turn_id = Some("turn:disagrees".into());
                            }
                            IllegalBindingCase::BindingWithoutCurrentTurnId => {
                                state.current_turn_id = None;
                            }
                            IllegalBindingCase::BlankActivationId => {
                                state
                                    .current_execution_binding
                                    .as_mut()
                                    .unwrap()
                                    .activation_id = Some("   ".into());
                            }
                            IllegalBindingCase::SameIndexMissingActivationId => {
                                state
                                    .current_execution_binding
                                    .as_mut()
                                    .unwrap()
                                    .activation_id = None;
                            }
                            IllegalBindingCase::RegressedTurnIndex => {
                                state.turn_index = 0;
                            }
                        })
                    },
                )));
            let err = f
                .commit_interruption(&format!("non-retryable-illegal-{label}"), label)
                .await
                .unwrap_err();
            assert_non_retryable(label, &err);
            assert_eq!(f.queue_status(&f.source.id)?, QueueEntryStatus::Dequeued);
            assert_eq!(f.checkpoint_state()?, "started");
        }

        // 6. Memory baseline invariant failure (记忆基线) while binding stays valid.
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(Arc::new(
                    |db, scope| {
                        rewrite_agent_state_in_db(db, &scope.agent_id, |state| {
                            state.working_memory.active_episode_id =
                                Some("tampered-baseline-episode".into());
                        })
                    },
                )));
            let err = f
                .commit_interruption("non-retryable-baseline", "baseline")
                .await
                .unwrap_err();
            assert!(
                matches!(
                    err.downcast_ref::<DispatchMemoryError>(),
                    Some(DispatchMemoryError::BaselineAdvanced)
                ),
                "expected BaselineAdvanced, got: {err:#}"
            );
            assert_non_retryable("memory_baseline", &err);
        }

        // 7. Quarantine (隔离): MissingStart certifies AgentLocalMissingStart and
        //    survives complete_bootstrap / wait_for_bootstrap as quarantine.
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            f.runtime.runtime_db().transaction(|tx| {
                tx.execute(
                    "DELETE FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND identity_incarnation=?2 AND turn_id=?3",
                    rusqlite::params!["default", f.scope().identity_incarnation, &f.turn_id],
                )?;
                Ok(())
            })?;
            let err = f
                .commit_interruption("non-retryable-missing-start", "missing_start")
                .await
                .unwrap_err();
            assert!(
                err.downcast_ref::<crate::runtime::AgentLocalMissingStart>()
                    .is_some(),
                "MissingStart must stay certified for startup quarantine: {err:#}"
            );
            let quarantine = f
                .runtime
                .startup_quarantine_claim(&err)
                .await
                .context("expected startup quarantine claim")?;
            f.runtime.complete_bootstrap(&Err(err), Some(quarantine));
            let waited = f.runtime.wait_for_bootstrap().await.unwrap_err();
            assert!(waited
                .downcast_ref::<crate::runtime::AgentStartupQuarantine>()
                .is_some());
            assert_non_retryable("quarantine_wait_for_bootstrap", &waited);
        }

        // 8. BUSY (#4743) preserves Storage / runtime_db_busy classification.
        {
            let busy = anyhow::Error::new(crate::runtime_db::RuntimeDbRetryableError::new(
                "sqlite_busy_regression",
                std::path::Path::new("runtime.sqlite"),
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    Some("database is locked".into()),
                ),
            ));
            let descriptor = describe_runtime_error(&busy);
            assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
            assert_eq!(descriptor.code, "runtime_db_busy");
            assert!(descriptor.retryable);
            assert!(busy
                .chain()
                .find_map(|s| s.downcast_ref::<RuntimeStateTransitionConflict>())
                .is_none());
        }

        // 9. Other "State changed" guard & Indeterminate certainty stay non-retryable.
        {
            let f = BootstrapInactiveQueueFixture::new().await?;
            let other_guard = anyhow!("unrelated original State changed");
            let descriptor = describe_runtime_error(&other_guard);
            assert_eq!(descriptor.domain, RuntimeErrorDomain::Unknown);
            assert_eq!(descriptor.code, "runtime_error");
            assert!(!descriptor.retryable);
            f.runtime.complete_bootstrap(&Err(other_guard), None);
            let waited = f.runtime.wait_for_bootstrap().await.unwrap_err();
            assert_non_retryable("other_state_changed_wait_for_bootstrap", &waited);

            let f2 = BootstrapInactiveQueueFixture::new().await?;
            let indeterminate = holon_storage::persistence::mark_persistence_failure(
                anyhow::Error::new(RuntimeStateTransitionConflict::concurrent_mutation(
                    BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE,
                    &f2.turn_id,
                )),
                PersistenceCertainty::Indeterminate,
                holon_storage::persistence::PersistenceFailurePhase::Commit,
                None,
            );
            f2.runtime.complete_bootstrap(&Err(indeterminate), None);
            let waited_indeterminate = f2.runtime.wait_for_bootstrap().await.unwrap_err();
            assert_non_retryable("indeterminate_wait_for_bootstrap", &waited_indeterminate);
        }

        // 10. Normal live-run dispatch path regression check.
        {
            let home = tempfile::tempdir()?;
            let workspace = tempfile::tempdir()?;
            let runtime = RuntimeHandle::new(
                "default",
                home.path().to_owned(),
                workspace.path().to_owned(),
                String::new(),
                Arc::new(StubProvider::new("unused")),
                "default".into(),
                crate::runtime::tests::support::context_config(),
            )?;
            runtime
                .storage()
                .enable_event_bus(crate::storage::EventBus::new(64))?;
            let source = runtime
                .enqueue(MessageEnvelope::new(
                    "default",
                    MessageKind::OperatorPrompt,
                    MessageOrigin::Operator {
                        actor_id: Some("normal-path".into()),
                        actor_display_name: None,
                    },
                    AuthorityClass::OperatorInstruction,
                    Priority::Normal,
                    MessageBody::Text {
                        text: "normal live dispatch".into(),
                    },
                ))
                .await?;
            let RunLoopPoll::Message(scheduled) =
                SchedulerDecisionExecutor::new(&runtime).poll().await?
            else {
                anyhow::bail!("normal dispatch was not claimed");
            };
            runtime
                .begin_dispatch_turn(
                    &scheduled.message,
                    None,
                    None,
                    scheduled
                        .dispatch_plan
                        .execution_admission_provenance
                        .clone(),
                    &scheduled.dispatch_plan.prior_closure,
                )
                .await?;
            let live_state = runtime.agent_state().await?;
            assert!(live_state.current_run_id.is_some());
            let turn_id = live_state.current_turn_id.clone().context("turn missing")?;
            let mut turn_record = runtime.runtime_db().transaction(|tx| {
                ContextDurableRead::new(tx, "default")
                    .turn_by_id(&turn_id)?
                    .context("turn record missing")
            })?;
            let terminal = TurnTerminalRecord {
                turn_id: turn_id.clone(),
                turn_index: live_state.turn_index,
                kind: TurnTerminalKind::Completed,
                reason: Some("normal_complete".into()),
                last_assistant_message: None,
                no_brief_reason: Some(crate::types::TurnNoBriefReason::ReducerOnly {
                    reason: "normal_complete".into(),
                }),
                checkpoint: None,
                completed_at: runtime.now(),
                duration_ms: 1,
            };
            turn_record.terminal = Some(TurnTerminalSummary::from_terminal(&terminal));
            let transition = crate::runtime::turn::TurnTerminalTransition {
                terminal,
                turn_record: runtime.own_produced_turn_record(turn_record).await?,
                prepared_work_item_completion: None,
                prepared_wait_for: None,
                provider_recovery_message: None,
                terminal_tool_executions: Vec::new(),
            };
            runtime
                .commit_queue_terminal_settlement(
                    QueueEntryRecord {
                        message_id: source.id.clone(),
                        agent_id: source.agent_id.clone(),
                        priority: source.priority.clone(),
                        status: QueueEntryStatus::Processed,
                        created_at: source.created_at,
                        updated_at: runtime.now(),
                    },
                    Vec::new(),
                    true,
                    Some(&transition),
                )
                .await?;
            let checkpoint: String = runtime.runtime_db().transaction(|tx| {
                tx.query_row(
                    "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2",
                    rusqlite::params!["default", &turn_id],
                    |row| row.get(0),
                )
                .map_err(Into::into)
            })?;
            assert_eq!(checkpoint, "done");
            let entry = runtime
                .runtime_db()
                .queue_entries()
                .latest(&source.id)?
                .context("settled entry missing")?;
            assert_eq!(entry.status, QueueEntryStatus::Processed);
        }
        Ok(())
    })
    .await
}
