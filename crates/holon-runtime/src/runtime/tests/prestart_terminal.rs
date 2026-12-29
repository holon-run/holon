//! An accepted Claim must still settle when setup fails before StartedTurn.
use super::support::{context_config, CountingProvider};
use crate::{
    runtime::RuntimeHandle,
    types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        QueueEntryStatus, TurnTerminalKind,
    },
};
use anyhow::{ensure, Context, Result};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

struct RuntimeTask(tokio::task::JoinHandle<Result<()>>);
impl Drop for RuntimeTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test]
async fn claimed_message_processing_start_failure_settles_without_a_started_turn() -> Result<()> {
    Box::pin(async {
        let home = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let provider = Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "provider must not run before the injected setup failure",
        });
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_owned(),
            workspace.path().to_owned(),
            String::new(),
            provider.clone(),
            "default".into(),
            context_config(),
        )?;
        let source = runtime
            .enqueue(MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "accepted input whose setup fails before StartedTurn".into(),
                },
            ))
            .await?;
        let actual_source = runtime
            .storage()
            .read_message_by_id(&source.id)?
            .context("original admitted source missing")?;
        ensure!(actual_source.message_seq.is_some());
        ensure!(runtime.agent_state().await?.current_turn_id.is_none());
        runtime.runtime_db().transaction(|tx| {
            // The sole queued message fails at exactly the pre-Start audit.
            // Claim, error/terminal audits and all remaining SQL stay writable.
            tx.execute_batch(
                "CREATE TRIGGER fixture_fail_processing_start_once
                 BEFORE INSERT ON audit_events
                 WHEN NEW.kind='message_processing_started'
                 BEGIN
                   SELECT RAISE(ABORT, 'injected_prestart_audit_failure');
                 END;",
            )?;
            Ok(())
        })?;
        let mut runner = RuntimeTask(tokio::spawn(runtime.clone().run()));
        let result: Result<()> = Box::pin(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if runner.0.is_finished() {
                        let output = (&mut runner.0).await;
                        anyhow::bail!(
                            "runtime exited before the original pre-Start failure settled: {output:?}"
                        );
                    }
                    if runtime
                        .runtime_db()
                        .queue_entries()
                        .latest(&source.id)?
                        .is_some_and(|entry| entry.status == QueueEntryStatus::Aborted)
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok::<(), anyhow::Error>(())
            })
            .await
            .context("pre-Start error left the original claim unsettled")??;

            let events = runtime.storage().read_recent_events(usize::MAX)?;
            ensure!(events.iter().any(|event| {
                event.kind == "queue_entry_claimed"
                    && event.data["message_id"].as_str() == Some(source.id.as_str())
            }), "the fixture must exercise an actual original Claim");
            ensure!(!events.iter().any(|event| {
                event.kind == "message_processing_started" || event.kind == "turn_started"
            }), "the injected failure must precede actual StartedTurn");
            let failure = events.iter().find(|event| {
                event.kind == "runtime_error"
                    && event.data["message_id"].as_str() == Some(source.id.as_str())
            }).context("the original runtime_error was not durably recorded")?;
            ensure!(serde_json::to_string(&failure.data)?
                .contains("injected_prestart_audit_failure"),
                "error settlement must preserve the original setup failure");
            let turns = runtime.storage().read_recent_turns(16)?;
            let terminal = turns.iter().find_map(|turn| {
                turn.terminal.as_ref().filter(|terminal| {
                    terminal.kind == TurnTerminalKind::Aborted
                        && terminal.reason.as_deref() == Some("runtime_error")
                })
            }).context("the accepted queue failure has no canonical aborted terminal")?;
            ensure!(terminal.kind == TurnTerminalKind::Aborted);
            let state = runtime.agent_state().await?;
            ensure!(state.pending == 0 && state.current_run_id.is_none());
            ensure!(provider.call_count().await == 0,
                "setup failure must not call the provider");
            ensure!(!runtime.runtime_db().queue_entries().latest_all()?.iter().any(|entry| {
                entry.message_id == source.id && entry.status == QueueEntryStatus::Dequeued
            }));
            let checkpoints: usize = runtime.runtime_db().transaction(|tx| {
                Ok(tx.query_row(
                    "SELECT COUNT(*) FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND identity_incarnation=?2",
                    rusqlite::params!["default",runtime.inner.identity_incarnation],
                    |row| row.get(0),
                )?)
            })?;
            ensure!(checkpoints == 0,
                "claim-only failure must not fabricate a dispatch memory Start");
            // A successful service shutdown and joined loop prove that settling
            // this error did not merely leave an already-failed background task.
            runtime.request_service_shutdown().await?;
            tokio::time::timeout(Duration::from_secs(5), &mut runner.0)
                .await
                .context("runtime did not exit after explicit shutdown")???;
            Ok(())
        }).await;
        if !runner.0.is_finished() {
            runner.0.abort();
            let _ = (&mut runner.0).await;
        }
        result
    }).await
}

fn channel_event_without_turn_id(text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::ChannelEvent,
        MessageOrigin::Channel {
            channel_id: "test-channel".into(),
            sender_id: Some("tester".into()),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
}

#[tokio::test]
async fn prebinding_unbound_open_attempt_readback_and_fence_agreement() -> Result<()> {
    use crate::domain::execution_protocol::{
        ExecutionAttempt, ExecutionAttemptState, ExecutionOutcome, ExecutionOutcomeRecord,
        WorkItemOutcome,
    };
    use crate::runtime::{
        scheduler_executor, terminal_execution_open_attempt_id,
        terminal_execution_settlement_witness, turn::TurnTerminalTransition,
        TerminalSettlementReadback,
    };
    use crate::runtime_db::repositories::upsert_turn_record_tx;
    use crate::runtime_db::transitions::TerminalSettlementFence;
    use crate::types::{QueueEntryRecord, TurnNoBriefReason, TurnRecord, TurnTriggerSummary};

    for turn_persisted in [false, true] {
        let home = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_owned(),
            workspace.path().to_owned(),
            String::new(),
            Arc::new(CountingProvider {
                calls: Mutex::new(0),
                reply: "unused",
            }),
            "default".into(),
            context_config(),
        )?;
        let source = runtime
            .enqueue(channel_event_without_turn_id(
                "prebinding readback and fence check",
            ))
            .await?;

        let scheduler_executor::RunLoopPoll::Message(mut scheduled) =
            scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await?
        else {
            anyhow::bail!("expected claimed channel event");
        };
        let db = &runtime.inner.runtime_db;
        let dequeued = db
            .queue_entries()
            .latest(&source.id)?
            .context("claimed queue entry missing")?;
        ensure!(dequeued.status == QueueEntryStatus::Dequeued);

        let attempt_id = terminal_execution_open_attempt_id(db, &dequeued)?
            .context("claimed message must have an open attempt")?;
        db.transaction(|tx| {
            let payload: String = tx.query_row(
                "SELECT json_remove(payload_json, '$.turn_id') FROM messages WHERE message_id = ?1",
                [&source.id],
                |row| row.get(0),
            )?;
            let hash = crate::runtime_db::evidence::content_hash(&payload);
            tx.execute(
                "UPDATE messages
                 SET turn_id = NULL, payload_json = ?1, content_hash = ?2
                 WHERE message_id = ?3",
                rusqlite::params![payload, hash, source.id],
            )?;
            tx.execute(
                "UPDATE execution_protocol_attempts
                 SET payload_json = json_remove(payload_json, '$.turn_id')
                 WHERE attempt_id = ?1",
                [&attempt_id],
            )?;
            Ok(())
        })?;
        scheduled.message.turn_id = None;
        if turn_persisted {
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
        }
        super::support::finish_claimed_test_run(&runtime).await;
        let execution_before = db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")?
            .context("execution protocol must be initialized")?;
        let attempt_before = &execution_before.attempts[&attempt_id];
        ensure!(attempt_before.state == ExecutionAttemptState::Open);
        ensure!(attempt_before.turn_id.is_none());
        ensure!(attempt_before.terminal_outcome_id.is_none());

        let terminal = runtime
            .build_turn_interrupted_record("input_evidence_not_prepared", None, 1)
            .await;
        {
            let mut request = crate::runtime::resident_work::WorkCaptureRequest::current();
            request.include_live = false;
            request.nonopen_limit = 0;
            request.required_turn_ids.insert(terminal.turn_id.clone());
            let mut mutation = runtime.begin_mutation().await?;
            mutation.prepare_owner_work_request(&request).await?;
        }
        let turn_record = runtime.build_turn_record(&terminal).await?;
        let transition = TurnTerminalTransition {
            terminal: terminal.clone(),
            turn_record,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        };
        let interrupted_record = QueueEntryRecord {
            status: QueueEntryStatus::Interrupted,
            updated_at: chrono::Utc::now(),
            ..dequeued.clone()
        };
        let witness = terminal_execution_settlement_witness(
            runtime.storage(),
            db,
            &interrupted_record,
            &transition,
        )?
        .context("open attempt should materialize interruption witness")?;

        ensure!(
            runtime.terminal_settlement_readback(
                &interrupted_record,
                &transition,
                Some(&witness),
            )? == TerminalSettlementReadback::NotCommitted,
            "turn_persisted={turn_persisted}: unbound open attempt must read back as NotCommitted"
        );
        let fence = TerminalSettlementFence::capture(
            db,
            &interrupted_record,
            &terminal.turn_id,
            Some(&attempt_id),
            None,
        )?;

        // Competing mutations must be rejected by both readback and fence capture.
        let original_attempt_payload: String = db.transaction(|tx| {
            Ok(tx.query_row(
                "SELECT payload_json FROM execution_protocol_attempts WHERE attempt_id = ?1",
                [&attempt_id],
                |row| row.get(0),
            )?)
        })?;

        // 1. Competing terminal attempt already referencing the same turn_id.
        let competing_id = format!("{attempt_id}:competing-turn");
        let competing_outcome_id = format!("outcome:competing:{attempt_id}");
        let competing = ExecutionAttempt {
            attempt_id: competing_id.clone(),
            state: ExecutionAttemptState::Interrupted,
            turn_id: Some(terminal.turn_id.clone()),
            terminal_outcome_id: Some(competing_outcome_id.clone()),
            terminal_at: Some(chrono::Utc::now().to_rfc3339()),
            ..attempt_before.clone()
        };
        let competing_outcome = ExecutionOutcomeRecord {
            outcome_id: competing_outcome_id.clone(),
            attempt_id: competing_id.clone(),
            outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Interrupted {
                reason: "prior_interrupted".into(),
            }),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO execution_protocol_attempts (
                     agent_id, attempt_id, lifecycle_state, source_identity_json,
                     source_generation, recovery_of_attempt_id, terminal_outcome_id, payload_json
                 )
                 VALUES ('default', ?1, 'interrupted', ?2, ?3, NULL, ?4, ?5)",
                rusqlite::params![
                    competing_id,
                    serde_json::to_string(&competing.source.identity)?,
                    competing.source.generation,
                    competing_outcome_id,
                    serde_json::to_string(&competing)?
                ],
            )?;
            tx.execute(
                "INSERT INTO execution_protocol_outcomes (agent_id, outcome_id, attempt_id, payload_json)
                 VALUES ('default', ?1, ?2, ?3)",
                rusqlite::params![
                    competing_outcome_id,
                    competing_id,
                    serde_json::to_string(&competing_outcome)?
                ],
            )?;
            Ok(())
        })?;
        ensure!(
            runtime.terminal_settlement_readback(
                &interrupted_record,
                &transition,
                Some(&witness),
            )? == TerminalSettlementReadback::Ambiguous
        );
        ensure!(TerminalSettlementFence::capture(
            db,
            &interrupted_record,
            &terminal.turn_id,
            Some(&attempt_id),
            None,
        )
        .is_err());
        db.transaction(|tx| {
            tx.execute(
                "DELETE FROM execution_protocol_outcomes WHERE outcome_id = ?1",
                [&competing_outcome_id],
            )?;
            tx.execute(
                "DELETE FROM execution_protocol_attempts WHERE attempt_id = ?1",
                [&competing_id],
            )?;
            Ok(())
        })?;

        // 2. Open attempt bound to a different turn_id.
        db.transaction(|tx| {
            tx.execute(
                "UPDATE execution_protocol_attempts
                 SET payload_json = json_set(payload_json, '$.turn_id', 'other-turn-id')
                 WHERE attempt_id = ?1",
                [&attempt_id],
            )?;
            Ok(())
        })?;
        ensure!(
            runtime.terminal_settlement_readback(
                &interrupted_record,
                &transition,
                Some(&witness),
            )? == TerminalSettlementReadback::Ambiguous
        );
        ensure!(TerminalSettlementFence::capture(
            db,
            &interrupted_record,
            &terminal.turn_id,
            Some(&attempt_id),
            None,
        )
        .is_err());

        // 3. Open attempt already carrying a terminal_outcome_id is rejected
        //    (invalid execution state cannot be accepted as NotCommitted or fenced).
        db.transaction(|tx| {
            tx.execute(
                "UPDATE execution_protocol_attempts
                 SET terminal_outcome_id = 'outcome:existing',
                     payload_json = json_set(?1, '$.terminal_outcome_id', 'outcome:existing')
                 WHERE attempt_id = ?2",
                rusqlite::params![original_attempt_payload, attempt_id],
            )?;
            Ok(())
        })?;
        ensure!(runtime
            .terminal_settlement_readback(&interrupted_record, &transition, Some(&witness))
            .is_err());
        ensure!(TerminalSettlementFence::capture(
            db,
            &interrupted_record,
            &terminal.turn_id,
            Some(&attempt_id),
            None,
        )
        .is_err());

        // Restore clean protocol state.
        db.transaction(|tx| {
            tx.execute(
                "UPDATE execution_protocol_attempts
                 SET terminal_outcome_id = NULL, payload_json = ?1
                 WHERE attempt_id = ?2",
                rusqlite::params![original_attempt_payload, attempt_id],
            )?;
            Ok(())
        })?;

        // 4. When turn was not persisted yet, an unrelated open Turn for the same
        //    message must fail both readback and fence validation.
        if !turn_persisted {
            let mut other_open_turn = TurnRecord::new("default", "other-open-turn", 1);
            other_open_turn.trigger = Some(TurnTriggerSummary::from_message(&source));
            db.transaction(|tx| upsert_turn_record_tx(tx, &other_open_turn))?;
            ensure!(
                runtime.terminal_settlement_readback(
                    &interrupted_record,
                    &transition,
                    Some(&witness),
                )? == TerminalSettlementReadback::Ambiguous
            );
            ensure!(TerminalSettlementFence::capture(
                db,
                &interrupted_record,
                &terminal.turn_id,
                Some(&attempt_id),
                None,
            )
            .is_err());

            // The previously captured pre-binding fence must also reject settlement
            // once durable Turn state has changed.
            let mut abort_terminal = terminal.clone();
            abort_terminal.kind = TurnTerminalKind::Aborted;
            abort_terminal.reason = Some("terminal_settlement_failed".into());
            abort_terminal.no_brief_reason = Some(TurnNoBriefReason::Aborted);
            let mut abort_turn = transition.turn_record.try_clone()?;
            abort_turn.set_terminal(&abort_terminal)?;
            let abort_transition = TurnTerminalTransition {
                terminal: abort_terminal,
                turn_record: abort_turn,
                prepared_work_item_completion: None,
                prepared_wait_for: None,
                provider_recovery_message: None,
                terminal_tool_executions: Vec::new(),
            };
            let abort_record = QueueEntryRecord {
                status: QueueEntryStatus::Aborted,
                updated_at: chrono::Utc::now(),
                ..dequeued.clone()
            };
            let err = Box::pin(
                runtime.commit_queue_terminal_settlement_with_evidence_inner(
                    abort_record,
                    Vec::new(),
                    true,
                    Some(&abort_transition),
                    None,
                    Vec::new(),
                    Vec::new(),
                    None,
                    Some(Box::new(fence)),
                ),
            )
            .await
            .unwrap_err();
            ensure!(
                format!("{err:#}").contains("terminal settlement"),
                "expected fence rejection, got: {err:#}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn unprepared_resident_input_domain_before_turn_binding_preserves_retryable_classification(
) -> Result<()> {
    use crate::domain::execution_protocol::ExecutionAttemptState;
    use crate::runtime::{
        scheduler_executor, terminal_execution_open_attempt_id, turn::TurnTerminalTransition,
        TerminalSettlementDisposition, TerminalSettlementReadback, TerminalSettlementStep,
    };
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError;
    use crate::runtime_error::{describe_runtime_error, RuntimeErrorDomain};
    use crate::types::QueueEntryRecord;

    for turn_persisted in [false, true] {
        let home = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_owned(),
            workspace.path().to_owned(),
            String::new(),
            Arc::new(CountingProvider {
                calls: Mutex::new(0),
                reply: "unused",
            }),
            "default".into(),
            context_config(),
        )?;
        let source = runtime
            .enqueue(channel_event_without_turn_id(
                "unprepared resident input domain regression",
            ))
            .await?;
        let scheduler_executor::RunLoopPoll::Message(mut scheduled) =
            scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await?
        else {
            anyhow::bail!("expected claimed external event");
        };
        let original_run_id = scheduled
            .running_state
            .current_run_id
            .clone()
            .context("claimed message must have a run_id")?;
        let db = &runtime.inner.runtime_db;
        let dequeued = db
            .queue_entries()
            .latest(&source.id)?
            .context("claimed queue entry missing")?;
        let attempt_id =
            terminal_execution_open_attempt_id(db, &dequeued)?.context("open attempt missing")?;
        db.transaction(|tx| {
            let payload: String = tx.query_row(
                "SELECT json_remove(payload_json, '$.turn_id') FROM messages WHERE message_id = ?1",
                [&source.id],
                |row| row.get(0),
            )?;
            let hash = crate::runtime_db::evidence::content_hash(&payload);
            tx.execute(
                "UPDATE messages
                 SET turn_id = NULL, payload_json = ?1, content_hash = ?2
                 WHERE message_id = ?3",
                rusqlite::params![payload, hash, source.id],
            )?;
            tx.execute(
                "UPDATE execution_protocol_attempts
                 SET payload_json = json_remove(payload_json, '$.turn_id')
                 WHERE attempt_id = ?1",
                [&attempt_id],
            )?;
            Ok(())
        })?;
        scheduled.message.turn_id = None;
        if turn_persisted {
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
        }
        super::support::finish_claimed_test_run(&runtime).await;
        let execution_before = db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")?
            .context("execution protocol missing")?;
        ensure!(execution_before.attempts[&attempt_id].turn_id.is_none());

        // Simulate terminal interruption settlement encountering `NotPreparedYet`
        // across both the initial write and confirmed-uncommitted retry (#5913),
        // even though Stage 4 (#6078) allows normal cold-resident settlements to
        // resolve pending message bodies via `CachedScopedEvidenceReader`.
        let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: "default".into(),
            identity_incarnation: runtime.inner.identity_incarnation,
        };
        {
            let mut mutation = runtime.begin_mutation().await?;
            mutation.unprepare_input_evidence_fixture().await?;
        }
        runtime
            .inner
            .terminal_transition_faults
            .lock()
            .unwrap()
            .extend([
            crate::runtime_db::transitions::TransitionFaultPoint::TerminalInputEvidenceNotPrepared,
            crate::runtime_db::transitions::TransitionFaultPoint::TerminalInputEvidenceNotPrepared,
        ]);

        let processing_err = anyhow::Error::new(InputEvidenceSnapshotError::NotPreparedYet {
            scope: scope.clone(),
            detail: "resident input domain",
        });
        *runtime.inner.terminal_settlement_trace.lock().unwrap() = Some(Vec::new());
        let settlement_err = runtime
            .finish_scheduled_message_processing(
                &scheduled.message,
                &original_run_id,
                std::time::Instant::now(),
                Err(processing_err),
            )
            .await
            .expect_err("unprepared resident input domain should bubble retryable error");

        let trace = runtime
            .inner
            .terminal_settlement_trace
            .lock()
            .unwrap()
            .take()
            .unwrap_or_default();
        ensure!(
            trace.contains(&TerminalSettlementStep::Readback(
                TerminalSettlementReadback::NotCommitted
            )),
            "turn_persisted={turn_persisted}: expected NotCommitted readback, got trace={trace:?}"
        );
        ensure!(
            !trace.contains(&TerminalSettlementStep::Readback(
                TerminalSettlementReadback::Ambiguous
            )),
            "turn_persisted={turn_persisted}: must not misclassify pre-binding attempt as Ambiguous: trace={trace:?}"
        );

        let desc = describe_runtime_error(&settlement_err);
        ensure!(
            desc.domain == RuntimeErrorDomain::Runtime
                && desc.code == "input_evidence_not_prepared"
                && desc.retryable,
            "turn_persisted={turn_persisted}: expected retryable input_evidence_not_prepared, got {desc:?}"
        );
        ensure!(
            db.queue_entries()
                .latest(&source.id)?
                .is_some_and(|entry| entry.status == QueueEntryStatus::Dequeued),
            "unsettled entry must remain Dequeued for bounded recovery"
        );

        // Even if a competing turn binding forces Ambiguous readback and causes
        // TerminalSettlementFence::capture to refuse abort authorization, the
        // bubbled error must still preserve retryable InputEvidenceNotPrepared.
        let terminal = runtime
            .build_turn_interrupted_record("input_evidence_not_prepared", None, 1)
            .await;
        {
            let mut request = crate::runtime::resident_work::WorkCaptureRequest::current();
            request.include_live = false;
            request.nonopen_limit = 0;
            request.required_turn_ids.insert(terminal.turn_id.clone());
            let mut mutation = runtime.begin_mutation().await?;
            mutation.prepare_owner_work_request(&request).await?;
        }
        let turn_record = runtime.build_turn_record(&terminal).await?;
        let transition = TurnTerminalTransition {
            terminal,
            turn_record,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        };
        let interrupted_record = QueueEntryRecord {
            status: QueueEntryStatus::Interrupted,
            updated_at: chrono::Utc::now(),
            ..dequeued.clone()
        };
        let original_attempt_payload: String = db.transaction(|tx| {
            Ok(tx.query_row(
                "SELECT payload_json FROM execution_protocol_attempts WHERE attempt_id = ?1",
                [&attempt_id],
                |row| row.get(0),
            )?)
        })?;
        db.transaction(|tx| {
            tx.execute(
                "UPDATE execution_protocol_attempts
                 SET payload_json = json_set(payload_json, '$.turn_id', 'other-turn-id')
                 WHERE attempt_id = ?1",
                [&attempt_id],
            )?;
            Ok(())
        })?;

        runtime.inject_next_terminal_transition_fault(
            crate::runtime_db::transitions::TransitionFaultPoint::TerminalInputEvidenceNotPrepared,
        );
        let fence_refused_err = runtime
            .commit_queue_terminal_settlement_resilient(
                interrupted_record.clone(),
                Vec::new(),
                &transition,
                None,
                Vec::new(),
                Vec::new(),
                1,
            )
            .await
            .expect_err("conflicting turn binding with unprepared input domain must fail");
        let fence_desc = describe_runtime_error(&fence_refused_err);
        ensure!(
            fence_desc.domain == RuntimeErrorDomain::Runtime
                && fence_desc.code == "input_evidence_not_prepared"
                && fence_desc.retryable,
            "fence refusal after NotPreparedYet must keep retryable classification, got {fence_desc:?}"
        );

        // Once the clean unbound attempt is restored, Stage 4 (#6078) completes
        // interrupted terminal settlement cleanly via `CachedScopedEvidenceReader`
        // even while `AgentSnapshot.input_evidence` remains `None`!
        db.transaction(|tx| {
            tx.execute(
                "UPDATE execution_protocol_attempts
                 SET payload_json = ?1
                 WHERE attempt_id = ?2",
                rusqlite::params![original_attempt_payload, attempt_id],
            )?;
            Ok(())
        })?;
        ensure!(runtime
            .inner
            .mutation_owner
            .capture()?
            .context("published root missing")?
            .input_evidence
            .is_none());
        let disposition = runtime
            .commit_queue_terminal_settlement_resilient(
                interrupted_record,
                Vec::new(),
                &transition,
                None,
                Vec::new(),
                Vec::new(),
                1,
            )
            .await?;
        ensure!(disposition == TerminalSettlementDisposition::Intended);
        ensure!(db
            .queue_entries()
            .latest(&source.id)?
            .is_some_and(|entry| entry.status == QueueEntryStatus::Interrupted));
        let execution_after = db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")?
            .context("execution protocol missing after settlement")?;
        ensure!(execution_after.attempts[&attempt_id].state == ExecutionAttemptState::Interrupted);
    }
    Ok(())
}
