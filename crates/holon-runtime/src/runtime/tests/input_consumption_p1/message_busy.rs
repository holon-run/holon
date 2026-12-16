use super::*;
use crate::runtime_db::write_queue::RuntimeDbWriteContext;

/// Acquire a real `BEGIN IMMEDIATE` write lock on an isolated second SQLite
/// connection to the runtime database, causing a DEFERRED read-to-write upgrade
/// on `RuntimeDbWriter` to fail with genuine SQLite `SQLITE_BUSY` (`5/5`).
fn real_sqlite_busy_write(runtime: &RuntimeHandle) -> anyhow::Error {
    let db = runtime.runtime_db();
    let db_path = db.path().to_path_buf();
    let competing = holon_storage::connection::open_connection(
        &db_path,
        &holon_storage::diagnostics::NO_DIAGNOSTICS,
    )
    .expect("open competing SQLite connection");
    competing
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("hold competing BEGIN IMMEDIATE lock");
    let err = db
        .transaction_deferred_once_with_context(
            RuntimeDbWriteContext::sync("message_evidence", "turn_records"),
            |tx| {
                tx.busy_timeout(std::time::Duration::from_millis(10))?;
                let _: i64 =
                    tx.query_row("SELECT COUNT(*) FROM turn_records", [], |row| row.get(0))?;
                tx.execute(
                    "DELETE FROM turn_records WHERE turn_id = '__nonexistent_busy_probe__'",
                    [],
                )?;
                Ok(())
            },
        )
        .expect_err("DEFERRED upgrade must fail with SQLITE_BUSY");
    let _ = competing.execute_batch("ROLLBACK;");
    let _ = db.transaction_once(|tx| {
        tx.busy_timeout(holon_storage::RUNTIME_DB_BUSY_TIMEOUT)?;
        Ok(())
    });
    err
}

struct RealBusyTurnProvider {
    db: Mutex<Option<RuntimeHandle>>,
}

#[async_trait]
impl AgentProvider for RealBusyTurnProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let runtime = self.db.lock().await.clone().expect("bound runtime handle");
        let busy_err = real_sqlite_busy_write(&runtime);
        Err(task_state_reducer::TaskTransitionRetryExhausted::new(busy_err).into())
    }
}

async fn operator(runtime: &RuntimeHandle) -> MessageEnvelope {
    runtime
        .enqueue(
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "private input".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::CliPrompt,
                AdmissionContext::LocalProcess,
            ),
        )
        .await
        .unwrap();
    start_without_provider(runtime).await
}

async fn settle(
    runtime: &RuntimeHandle,
    message: &MessageEnvelope,
    error: anyhow::Error,
) -> Result<()> {
    let run = runtime.agent_state().await?.current_run_id.unwrap();
    runtime
        .finish_scheduled_message_processing(message, &run, std::time::Instant::now(), Err(error))
        .await
}

#[tokio::test(start_paused = true)]
async fn operator_busy_on_real_scheduled_turn_is_not_message_replay_authority() {
    let provider = Arc::new(RealBusyTurnProvider {
        db: Mutex::new(None),
    });
    let harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    *provider.db.lock().await = Some(runtime.clone());
    runtime
        .enqueue(
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "private input".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::CliPrompt,
                AdmissionContext::LocalProcess,
            ),
        )
        .await
        .unwrap();

    let scheduled = claim_model_input(runtime).await;
    let message = scheduled.message.clone();
    let run_id = runtime.agent_state().await.unwrap().current_run_id.unwrap();
    let started = std::time::Instant::now();
    let result = Box::pin(runtime.process_message_with_plan_deferred(
        scheduled.message,
        scheduled.dispatch_plan,
        &scheduled.scheduler_decision,
    ))
    .await;
    assert!(result.is_err(), "turn must fail with real SQLITE_BUSY");
    runtime
        .finish_scheduled_message_processing(&message, &run_id, started, result)
        .await
        .unwrap();
    drop(scheduled.run_completion);

    let (harness, startup) = harness.recover_daemon_startup().await;
    let runtime = harness.runtime();
    assert_eq!(startup.interrupted_execution_attempts, 0);
    assert_eq!(
        runtime.recover_scheduler_bootstrap_claims().await.unwrap(),
        0
    );
    assert!(runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .is_some());
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    let events = runtime.storage().read_recent_events(100).unwrap();
    let event = |kind: &str| {
        let mut matches = events
            .iter()
            .filter(|e| e.kind == kind && e.data["message_id"] == message.id);
        let event = matches.next().unwrap();
        assert!(matches.next().is_none());
        &event.data
    };
    let failure = event("runtime_error");
    assert_eq!(failure["code"], "runtime_db_busy");
    assert_eq!(failure["intended_status"], "aborted");
    assert_eq!(failure["settlement_reason"], "runtime_error");
    assert_eq!(failure["safe_context"]["operation"], "message_evidence");
    assert_eq!(failure["safe_context"]["table"], "turn_records");
    assert_eq!(failure["safe_context"]["phase"], "callback");
    assert_eq!(failure["safe_context"]["attempt"], "original");
    assert_eq!(
        failure["safe_context"]["certainty"],
        "definitely_not_committed"
    );
    assert_eq!(failure["safe_context"]["sqlite_code"], "5");
    assert_eq!(failure["safe_context"]["sqlite_extended_code"], "5");
    assert!(!failure.to_string().contains("private"));
    assert_eq!(event("queue_entry_settled")["reason"], "runtime_error");
    let artifact = runtime
        .agent_state()
        .await
        .unwrap()
        .last_runtime_failure
        .unwrap()
        .failure_artifact
        .unwrap();
    assert_eq!(artifact.metadata["operation"], "message_evidence");
    assert_eq!(artifact.metadata["sqlite_extended_code"], "5");
    assert!(artifact.source_chain.is_empty());
}

#[tokio::test(start_paused = true)]
async fn rolled_back_settlement_is_not_a_terminal_receipt() {
    let provider = Arc::new(BatchProvider::default());
    let harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    let message = operator(runtime).await;
    runtime
        .runtime_db()
        .transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER reject_settlement BEFORE INSERT ON audit_events
                 WHEN NEW.kind = 'queue_entry_settled' BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(settle(runtime, &message, real_sqlite_busy_write(runtime))
        .await
        .is_err());
    let status = |r: &RuntimeHandle| {
        r.runtime_db()
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .unwrap()
            .status
    };
    assert_eq!(status(runtime), QueueEntryStatus::Dequeued);
    assert!(!runtime
        .storage()
        .read_recent_events(128)
        .unwrap()
        .iter()
        .any(
            |e| matches!(e.kind.as_str(), "queue_entry_settled" | "runtime_error")
                && e.data["message_id"] == message.id
        ));
    runtime
        .runtime_db()
        .transaction(|tx| {
            tx.execute_batch("DROP TRIGGER reject_settlement")?;
            Ok(())
        })
        .unwrap();
    let (harness, _) = harness.recover_daemon_startup().await;
    let runtime = harness.runtime();
    assert!(runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .is_some());
    assert_eq!(status(runtime), QueueEntryStatus::Interrupted);
    assert!(provider.requests.lock().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn terminal_write_rollback_settles_once_without_running_the_message_again() {
    let provider = Arc::new(BatchProvider::default());
    let harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    let message = operator(runtime).await;
    runtime.inject_next_terminal_transition_fault(
        crate::runtime_db::transitions::TransitionFaultPoint::AfterTerminalTurnRecordWrite,
    );
    settle(runtime, &message, real_sqlite_busy_write(runtime))
        .await
        .unwrap();
    let (harness, _) = harness.recover_daemon_startup().await;
    let runtime = harness.runtime();
    assert!(runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .is_some());
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    let events = runtime.storage().read_recent_events(128).unwrap();
    let mut receipts = events
        .iter()
        .filter(|e| e.kind == "queue_entry_settled" && e.data["message_id"] == message.id);
    assert_eq!(receipts.next().unwrap().data["reason"], "runtime_error");
    assert!(receipts.next().is_none());
    assert!(provider.requests.lock().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn active_task_busy_closes_the_failed_source_without_model_delivery() {
    let provider = Arc::new(BatchProvider::default());
    let harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    let owner = runtime
        .create_work_item(
            "busy task".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            vec![],
        )
        .await
        .unwrap();
    runtime.pick_work_item(owner.id.clone()).await.unwrap();
    let id = publish_owner_result(runtime, &owner.id, "busy-command".into(), "task result").await;
    let offset = Utc::now()
        .signed_duration_since(harness.now())
        .to_std()
        .unwrap();
    harness
        .advance(offset + std::time::Duration::from_secs(60))
        .await;
    let runtime = harness.runtime();
    let anchor = start_without_provider(runtime).await;
    assert_eq!(anchor.id, id);
    let binding = runtime
        .agent_state()
        .await
        .unwrap()
        .current_execution_binding
        .unwrap();
    assert_eq!(binding.source_message_id, id);
    assert_eq!(binding.work_item_id.as_ref(), Some(&owner.id));
    let activation = binding.activation_id.unwrap();
    let now = runtime.now();
    runtime
        .apply_task_result_operation((&id, &activation, now), || {
            crate::runtime_db::transitions::TaskResultOperation::AdmitMessage {
                message_id: id.clone(),
                activation_id: activation.clone(),
                projection: None,
                at: now,
            }
        })
        .await
        .unwrap();
    runtime
        .admit_idle_task_results(&anchor, 24 * 1024)
        .await
        .unwrap();
    assert!(runtime
        .attach_idle_sender_inputs(&anchor, 24 * 1024)
        .await
        .unwrap());
    use crate::runtime_db::task_result_settlement::{
        TaskResultSettlementDisposition, TaskResultSettlementState,
    };
    let admitted = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&id)
        .unwrap()
        .unwrap();
    assert_eq!(admitted.activation_id.as_ref(), Some(&activation));
    assert_eq!(admitted.work_item_id.as_ref(), Some(&owner.id));
    assert_eq!(admitted.message_id, id);
    assert_eq!(admitted.task_id, "busy-command");
    assert_eq!(admitted.rejoin_generation, 1);
    assert_eq!(
        admitted.source,
        crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
            parent_turn_id: "p1-result-parent-busy-command".into()
        }
    );
    assert_eq!(admitted.state, TaskResultSettlementState::CallerAdmitted);
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .classify_obligation(&admitted, None, Some(&owner.id))
            .unwrap(),
        crate::runtime_db::task_result_settlement::TaskResultObligation::InFlight {
            activation_id: activation.clone()
        }
    );
    settle(runtime, &anchor, real_sqlite_busy_write(runtime))
        .await
        .unwrap();
    assert_busy_abort(runtime, &anchor);
    let (harness, _) = harness.recover_daemon_startup().await;
    let runtime = harness.runtime();
    runtime.recover_scheduler_bootstrap_claims().await.unwrap();
    assert_busy_abort(runtime, &anchor);
    let record = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&id)
        .unwrap()
        .unwrap();
    assert_eq!(record.result_identity, admitted.result_identity);
    assert_eq!(record.activation_id, admitted.activation_id);
    assert_eq!(record.source, admitted.source);
    assert_eq!(record.work_item_id, admitted.work_item_id);
    assert_eq!(record.rejoin_generation, admitted.rejoin_generation);
    assert!(record.last_recovery_root_attempt_id.is_none());
    assert_eq!(record.state, TaskResultSettlementState::Settled);
    assert_eq!(
        record.disposition,
        Some(TaskResultSettlementDisposition::InterruptedReplaySourceFinal)
    );
    assert_eq!(record.recovery_attempts, 0);
    harness.advance(std::time::Duration::from_secs(600)).await;
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert!(provider.requests.lock().await.is_empty());
}

fn assert_busy_abort(runtime: &RuntimeHandle, anchor: &MessageEnvelope) {
    let id = &anchor.id;
    assert_eq!(
        runtime.storage().read_message_by_id(id).unwrap().as_ref(),
        Some(anchor)
    );
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    let events = runtime.storage().read_recent_events(128).unwrap();
    for (kind, key, value) in [
        ("runtime_error", "code", "runtime_db_busy"),
        ("queue_entry_settled", "reason", "runtime_error"),
    ] {
        let mut matches = events
            .iter()
            .filter(|e| e.kind == kind && e.data["message_id"] == id.as_str());
        let data = &matches.next().unwrap().data;
        assert_eq!(data[key], value);
        if kind == "runtime_error" {
            assert_eq!(data["safe_context"]["operation"], "message_evidence");
            assert_eq!(data["safe_context"]["phase"], "callback");
            assert_eq!(data["safe_context"]["attempt"], "original");
            assert_eq!(
                data["safe_context"]["certainty"],
                "definitely_not_committed"
            );
            assert_eq!(data["safe_context"]["sqlite_code"], "5");
            assert_eq!(data["safe_context"]["sqlite_extended_code"], "5");
            assert!(!data.to_string().contains("private"));
        }
        assert!(matches.next().is_none());
    }
}

// The failed wake is final, not replayed. A result it never admitted
// remains independently eligible under the scanner's existing budget.
pub(in crate::runtime) async fn fail_wake_before_admission(
    harness: &mut LifecycleHarness,
    source: &str,
) {
    let runtime = harness.runtime();
    assert!(runtime.emit_due_task_result_recovery().await.unwrap());
    let wake = start_without_provider(runtime).await;
    assert!(matches!(
        &wake.origin,
        MessageOrigin::System { subsystem } if subsystem == "task_result_recovery"
    ));
    settle(runtime, &wake, real_sqlite_busy_write(runtime))
        .await
        .unwrap();
    harness.restart();
    let runtime = harness.runtime();
    runtime.recover_scheduler_bootstrap_claims().await.unwrap();
    assert_busy_abort(runtime, &wake);
    let pending = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(source)
        .unwrap()
        .unwrap();
    assert_eq!(
        pending.state,
        crate::runtime_db::task_result_settlement::TaskResultSettlementState::PersistedPending
    );
    assert_eq!(pending.recovery_attempts, 0);
    assert!(pending.last_recovery_root_attempt_id.is_none());
}
