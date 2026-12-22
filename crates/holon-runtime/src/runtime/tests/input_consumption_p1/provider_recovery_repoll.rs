use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const RECOVERY_REPOLL_DEADLINE: Duration = Duration::from_secs(10);

struct RepeatedRecoveryThenInterruptProvider {
    calls: Arc<AtomicUsize>,
    interrupt_turn_started: Arc<tokio::sync::Notify>,
    observed_prompts: Arc<Mutex<Vec<String>>>,
    allow_post_abort_completion: bool,
}

#[async_trait]
impl AgentProvider for RepeatedRecoveryThenInterruptProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.observed_prompts
            .lock()
            .await
            .push(format!("{:?}", request.conversation));
        match call {
            // Turn 1 (M1), round 1: accept output to cross the side-effect boundary.
            1 => Ok(ProviderTurnResponse {
                normalized_token_usage: None,
                blocks: vec![ModelBlock::Text {
                    text: "partial output before first provider recovery failure".into(),
                }],
                stop_reason: Some("max_output_tokens".into()),
                input_tokens: 10,
                output_tokens: 5,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            }),
            // Turn 1 (M1), round 2: fail with fallback -> ProviderFailedNeedsRecovery -> queues R1.
            2 => Err(DeferredFallbackProvider::failure(
                "openai/gpt-5.4",
                "anthropic/claude-sonnet-4-6",
            )),
            // Turn 2 (R1), round 1: accept output to cross the side-effect boundary again.
            3 => Ok(ProviderTurnResponse {
                normalized_token_usage: None,
                blocks: vec![ModelBlock::Text {
                    text: "partial output before second provider recovery failure".into(),
                }],
                stop_reason: Some("max_output_tokens".into()),
                input_tokens: 10,
                output_tokens: 5,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            }),
            // Turn 2 (R1), round 2: repeat provider recovery failure -> queues R2.
            4 => Err(DeferredFallbackProvider::failure(
                "anthropic/claude-sonnet-4-6",
                "openai/gpt-5.4",
            )),
            // Turn 3 (R2): signal that the second recovery turn is active and wait for
            // interruption (either in-process CurrentRunAborted or daemon_shutdown).
            5 => {
                self.interrupt_turn_started.notify_one();
                std::future::pending::<Result<ProviderTurnResponse>>().await
            }
            // Turn 4 (in-process path only): queued ordinary input dispatched after abort.
            6 if self.allow_post_abort_completion => Ok(ProviderTurnResponse {
                normalized_token_usage: None,
                blocks: vec![ModelBlock::Text {
                    text: "ordinary input completed after in-process abort".into(),
                }],
                stop_reason: None,
                input_tokens: 10,
                output_tokens: 5,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            }),
            other => panic!("unexpected provider call #{other}"),
        }
    }

    fn select_model_lineage(
        &self,
        _: &crate::config::ModelRouteRef,
    ) -> Option<Arc<dyn AgentProvider>> {
        Some(Arc::new(Self {
            calls: self.calls.clone(),
            interrupt_turn_started: self.interrupt_turn_started.clone(),
            observed_prompts: self.observed_prompts.clone(),
            allow_post_abort_completion: self.allow_post_abort_completion,
        }))
    }
}

struct PostRestartRecoveryProvider {
    calls: Arc<AtomicUsize>,
    observed_prompts: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl AgentProvider for PostRestartRecoveryProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.observed_prompts
            .lock()
            .await
            .push(format!("{:?}", request.conversation));
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![ModelBlock::Text {
                text: format!("post-restart completion #{call}"),
            }],
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 5,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }

    fn select_model_lineage(
        &self,
        _: &crate::config::ModelRouteRef,
    ) -> Option<Arc<dyn AgentProvider>> {
        Some(Arc::new(Self {
            calls: self.calls.clone(),
            observed_prompts: self.observed_prompts.clone(),
        }))
    }
}

fn ordinary_operator_prompt(text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
    .with_admission(
        MessageDeliverySurface::CliPrompt,
        AdmissionContext::LocalProcess,
    )
}

fn assignment_turn_ids(runtime: &RuntimeHandle, message_id: &str) -> Vec<String> {
    runtime
        .inner
        .runtime_db
        .with_read(|connection| {
            let mut stmt = connection.prepare(
                "SELECT turn_id FROM conversation_input_assignments
                 WHERE agent_id = 'default' AND message_id = ?1
                 ORDER BY rowid ASC",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![message_id], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap()
}

async fn wait_for_queue_status(
    runtime: &RuntimeHandle,
    message_id: &str,
    expected: QueueEntryStatus,
) {
    tokio::time::timeout(RECOVERY_REPOLL_DEADLINE, async {
        loop {
            let status = runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(message_id)
                .unwrap()
                .unwrap()
                .status;
            if status == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "message {message_id} did not reach {expected:?}; state={:?}; queue={:?}; events={:?}",
            runtime.storage().read_agent().unwrap(),
            runtime.storage().latest_queue_entries().unwrap(),
            runtime.storage().read_recent_events(32).unwrap(),
        );
    });
}

fn assert_repeated_provider_recovery_failures(runtime: &RuntimeHandle) {
    let turns = runtime.storage().read_recent_turns(16).unwrap();
    let recovery_failure_turns = turns
        .iter()
        .filter(|turn| {
            turn.terminal
                .as_ref()
                .is_some_and(|t| t.kind == TurnTerminalKind::ProviderFailedNeedsRecovery)
        })
        .count();
    assert!(
        recovery_failure_turns >= 2,
        "expected at least 2 provider_failed_needs_recovery turns, got {recovery_failure_turns}: {turns:?}"
    );
}

fn assert_queued_ordinary_settled_once(
    runtime: &RuntimeHandle,
    initial_input: &MessageEnvelope,
    queued_ordinary: &MessageEnvelope,
    observed_prompts: &[String],
    expected_prompt_marker: &str,
) {
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&initial_input.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&queued_ordinary.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );

    let assignments = assignment_turn_ids(runtime, &queued_ordinary.id);
    assert_eq!(
        assignments.len(),
        1,
        "queued ordinary input must have exactly one conversation_input_assignments row: {assignments:?}"
    );
    let settled_turn = runtime
        .storage()
        .read_turn_by_id(&assignments[0])
        .unwrap()
        .expect("assigned turn record for queued ordinary input");
    assert!(
        settled_turn.input_message_ids.contains(&queued_ordinary.id),
        "assigned turn must record queued ordinary input id: {settled_turn:?}"
    );
    assert_eq!(
        settled_turn.terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );

    let all_entries = runtime.storage().latest_queue_entries().unwrap();
    assert!(
        all_entries.iter().all(|entry| !matches!(
            entry.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        )),
        "no pending or interrupted queue entries should remain: {all_entries:?}"
    );

    let settled_events = runtime
        .storage()
        .read_recent_events(128)
        .unwrap()
        .into_iter()
        .filter(|event| {
            event.kind == "queue_entry_settled"
                && event.data["message_id"] == queued_ordinary.id
                && event.data["status"] == "processed"
        })
        .count();
    assert_eq!(
        settled_events, 1,
        "queued ordinary input must settle as processed exactly once"
    );

    let matching_prompts = observed_prompts
        .iter()
        .filter(|prompt| prompt.contains(expected_prompt_marker))
        .count();
    assert_eq!(
        matching_prompts, 1,
        "queued ordinary input must be dispatched to provider exactly once: {observed_prompts:?}"
    );
}

#[tokio::test]
async fn p1_runtime_loop_repolls_queued_ordinary_input_after_repeated_provider_recovery_and_in_process_abort(
) {
    let state_dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();

    let interrupt_turn_started = Arc::new(tokio::sync::Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(RepeatedRecoveryThenInterruptProvider {
        calls: calls.clone(),
        interrupt_turn_started: interrupt_turn_started.clone(),
        observed_prompts: prompts.clone(),
        allow_post_abort_completion: true,
    });

    let runtime = RuntimeHandle::new(
        "default",
        state_dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);

    let initial_input = runtime
        .enqueue(ordinary_operator_prompt(
            "initial resident input triggering repeated provider recovery before in-process abort",
        ))
        .await
        .unwrap();

    let mut runner = tokio::spawn(runtime.clone().run());

    tokio::time::timeout(RECOVERY_REPOLL_DEADLINE, async {
        tokio::select! {
            _ = interrupt_turn_started.notified() => {}
            result = &mut runner => panic!("runtime exited before second recovery turn started: {result:?}"),
        }
    })
    .await
    .expect("repeated provider recovery failures should advance to third turn");

    let ordinary_marker = "queued-ordinary-after-in-process-abort-5718";
    let queued_ordinary = runtime
        .enqueue(ordinary_operator_prompt(ordinary_marker))
        .await
        .unwrap();

    // Verify the ordinary input is still queued and not claimed early before interruption.
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&queued_ordinary.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued
    );
    assert!(
        assignment_turn_ids(&runtime, &queued_ordinary.id).is_empty(),
        "queued ordinary input must not be assigned before the active recovery turn is aborted"
    );

    // Inject in-process CurrentRunAborted (non-daemon_shutdown) keeping the runtime loop alive.
    let active_run_id = runtime
        .agent_state()
        .await
        .unwrap()
        .current_run_id
        .expect("second recovery run must be active before abort");
    let abort_outcome = runtime
        .abort_current_run(CurrentRunAbortRequest {
            run_id: Some(active_run_id.clone()),
            mode: CurrentRunAbortMode::IdleAfterAbort,
        })
        .await
        .unwrap();
    assert_eq!(abort_outcome.run_id, active_run_id);

    // Without any manual poll() or new external enqueue/notify, the live runtime loop must
    // finish interrupted dispatch and then claim, dispatch, and settle the queued ordinary input.
    wait_for_queue_status(&runtime, &queued_ordinary.id, QueueEntryStatus::Processed).await;

    runtime.request_service_shutdown().await.unwrap();
    tokio::time::timeout(RECOVERY_REPOLL_DEADLINE, runner)
        .await
        .expect("runtime loop should stop cleanly")
        .unwrap()
        .unwrap();

    assert_repeated_provider_recovery_failures(&runtime);
    let events = runtime.storage().read_recent_events(128).unwrap();
    assert!(
        events.iter().any(|event| {
            event.kind == "message_processing_aborted"
                && event.data["run_id"] == active_run_id
                && event.data["reason"] == "operator_aborted"
        }),
        "expected non-daemon_shutdown CurrentRunAborted event for aborted recovery turn: {events:?}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        6,
        "expected 2 calls for M1 + 2 calls for R1 + 1 aborted call for R2 + 1 call for M2"
    );
    let observed_prompts = prompts.lock().await.clone();
    assert_queued_ordinary_settled_once(
        &runtime,
        &initial_input,
        &queued_ordinary,
        &observed_prompts,
        ordinary_marker,
    );
}

#[tokio::test]
async fn p1_runtime_loop_repolls_queued_ordinary_input_after_repeated_provider_recovery_and_daemon_shutdown(
) {
    let state_dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();

    let interrupt_turn_started = Arc::new(tokio::sync::Notify::new());
    let first_phase_calls = Arc::new(AtomicUsize::new(0));
    let first_phase_prompts = Arc::new(Mutex::new(Vec::new()));
    let initial_provider = Arc::new(RepeatedRecoveryThenInterruptProvider {
        calls: first_phase_calls.clone(),
        interrupt_turn_started: interrupt_turn_started.clone(),
        observed_prompts: first_phase_prompts.clone(),
        allow_post_abort_completion: false,
    });

    let runtime = RuntimeHandle::new(
        "default",
        state_dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        initial_provider,
        "default".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);

    let initial_input = runtime
        .enqueue(ordinary_operator_prompt(
            "initial resident input triggering repeated provider recovery failures",
        ))
        .await
        .unwrap();

    let mut runner = tokio::spawn(runtime.clone().run());

    tokio::time::timeout(RECOVERY_REPOLL_DEADLINE, async {
        tokio::select! {
            _ = interrupt_turn_started.notified() => {}
            result = &mut runner => panic!("runtime exited before second recovery turn started: {result:?}"),
        }
    })
    .await
    .expect("repeated provider recovery failures should advance to third turn");

    // Queue an ordinary input while the interrupted recovery turn is active; it must
    // remain queued until recovery after daemon_shutdown finishes.
    let ordinary_marker = "queued-ordinary-after-daemon-shutdown-5718";
    let queued_ordinary = runtime
        .enqueue(ordinary_operator_prompt(ordinary_marker))
        .await
        .unwrap();

    assert!(
        assignment_turn_ids(&runtime, &queued_ordinary.id).is_empty(),
        "queued ordinary input must not be assigned before daemon_shutdown"
    );

    // Inject daemon-shutdown interruption while the second recovery turn is active.
    runtime.request_service_shutdown().await.unwrap();
    tokio::time::timeout(RECOVERY_REPOLL_DEADLINE, runner)
        .await
        .expect("runtime loop should stop cleanly after daemon_shutdown")
        .unwrap()
        .unwrap();

    let persisted_after_shutdown = runtime.storage().read_agent().unwrap().unwrap();
    assert_eq!(persisted_after_shutdown.status, AgentStatus::AwakeIdle);
    assert_eq!(persisted_after_shutdown.current_run_id, None);
    let shutdown_terminal = persisted_after_shutdown
        .last_turn_terminal
        .as_ref()
        .expect("daemon_shutdown should persist interrupted turn terminal");
    assert_eq!(shutdown_terminal.kind, TurnTerminalKind::Interrupted);
    assert_eq!(shutdown_terminal.reason.as_deref(), Some("daemon_shutdown"));

    assert_repeated_provider_recovery_failures(&runtime);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&queued_ordinary.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued,
        "ordinary input must still be queued before restart recovery"
    );
    assert_eq!(first_phase_calls.load(Ordering::SeqCst), 5);

    drop(runtime);

    // Restart a fresh runtime over the same durable state with NO manual poll() and NO new
    // external enqueue/notify. The runtime loop must recover the interrupted recovery turn
    // and then claim, dispatch, and settle the queued ordinary input exactly once.
    let restart_calls = Arc::new(AtomicUsize::new(0));
    let restart_prompts = Arc::new(Mutex::new(Vec::new()));
    let restart_provider = Arc::new(PostRestartRecoveryProvider {
        calls: restart_calls.clone(),
        observed_prompts: restart_prompts.clone(),
    });
    let recovered = RuntimeHandle::new(
        "default",
        state_dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        restart_provider,
        "default".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&recovered);

    let recovered_runner = tokio::spawn(recovered.clone().run());

    wait_for_queue_status(&recovered, &queued_ordinary.id, QueueEntryStatus::Processed).await;

    // Shut down recovered loop cleanly before asserting final durable invariants.
    recovered.request_service_shutdown().await.unwrap();
    tokio::time::timeout(RECOVERY_REPOLL_DEADLINE, recovered_runner)
        .await
        .expect("recovered runtime loop should stop cleanly")
        .unwrap()
        .unwrap();

    assert_eq!(
        restart_calls.load(Ordering::SeqCst),
        2,
        "expected 1 call for recovered R2 + 1 call for queued ordinary input M2"
    );
    let observed_prompts = restart_prompts.lock().await.clone();
    assert_queued_ordinary_settled_once(
        &recovered,
        &initial_input,
        &queued_ordinary,
        &observed_prompts,
        ordinary_marker,
    );
}
