use super::*;
use crate::runtime::tests::support::context_config;
use tempfile::tempdir;

#[tokio::test]
async fn queued_stop_preserves_its_original_consuming_run_until_terminal_settlement() {
    assert_queued_control_settles_its_original_reducer_run(ControlAction::Stop).await;
}

#[tokio::test]
async fn queued_start_preserves_its_original_consuming_run_until_terminal_settlement() {
    assert_queued_control_settles_its_original_reducer_run(ControlAction::Start).await;
}

async fn assert_queued_control_settles_its_original_reducer_run(action: ControlAction) {
    let is_stop = action == ControlAction::Stop;
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let message = runtime
        .enqueue(MessageEnvelope::new(
            "default",
            MessageKind::Control,
            MessageOrigin::System {
                subsystem: "queued-control-regression".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: if is_stop { "stop" } else { "start" }.into(),
            },
        ))
        .await
        .unwrap();
    let loop_task = tokio::spawn(runtime.clone().run());
    let settlement = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&message.id)
                .unwrap()
                .is_some_and(|entry| entry.status == QueueEntryStatus::Processed)
            {
                break;
            }
            assert!(
                !loop_task.is_finished(),
                "queued Control failed before terminal settlement"
            );
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        settlement.is_ok(),
        "queued Control did not settle: queue={:?}, state={:?}",
        runtime.inner.runtime_db.queue_entries().latest(&message.id),
        runtime.inner.runtime_db.agent_states().latest("default"),
    );
    let key = ControlKey {
        agent_id: "default".into(),
        identity_incarnation: runtime.inner.identity_incarnation,
        command_id: format!("control-message/v1:{}", message.id),
    };
    let invocation = ControlInvocation {
        action,
        source: ControlSource::ControlMessage {
            message_id: message.id.clone(),
        },
        authority_class: message.authority_class,
    };
    let receipt = runtime
        .inner
        .runtime_db
        .control_receipt(&key, &invocation, None)
        .unwrap()
        .unwrap();
    assert!(receipt.outcome.original_current_run_id.is_some());
    assert!(receipt.outcome.aborted_run_id.is_none());
    assert!(receipt.outcome.interrupted_attempt_ids.is_empty());
    assert!(receipt.obligation_ids.is_empty());
    // Control is reducer-only: it settles its actual Turn/queue without
    // inventing a Command execution attempt.
    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap();
    assert!(!protocol.as_ref().is_some_and(|protocol| protocol
        .attempts
        .values()
        .any(|attempt| attempt.source_message_id.as_deref() == Some(message.id.as_str()))));
    let assignment: String = runtime.inner.runtime_db.connection().unwrap().query_row(
        "SELECT turn_id FROM conversation_input_assignments WHERE agent_id='default' AND message_id=?1",
        [&message.id], |row| row.get(0),
    ).unwrap();
    let turn: TurnRecord = runtime
        .inner
        .runtime_db
        .connection()
        .unwrap()
        .query_row(
            "SELECT payload_json FROM turn_records WHERE agent_id='default' AND turn_id=?1",
            [&assignment],
            |row| row.get::<_, String>(0),
        )
        .map(|payload| serde_json::from_str(&payload).unwrap())
        .unwrap();
    assert_eq!(turn.run_id, receipt.outcome.original_current_run_id);
    assert_eq!(
        turn.trigger.unwrap().message_id.as_deref(),
        Some(message.id.as_str())
    );
    assert!(turn.terminal.is_some());
    if is_stop {
        assert_eq!(
            runtime.agent_state().await.unwrap().status,
            AgentStatus::Stopped
        );
    } else {
        assert!(!receipt.outcome.changed);
        assert_ne!(
            runtime.agent_state().await.unwrap().status,
            AgentStatus::Stopped
        );
    }
    runtime.request_service_shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), loop_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    runtime.join_owned_mutations().await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        runtime.inner.control_cancellations.drain_retiring(),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn stop_keeps_a_durable_absence_obligation_for_a_run_without_local_memory() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.state.status = AgentStatus::AwakeRunning;
    mutation.state.current_run_id = Some("legacy-run-with-no-handle".into());
    mutation
        .persist_state(&runtime.inner.storage)
        .await
        .unwrap();
    drop(mutation);
    let key = ControlKey {
        agent_id: "default".into(),
        identity_incarnation: runtime.inner.identity_incarnation,
        command_id: "stop-absent-run".into(),
    };
    let invocation = ControlInvocation {
        action: ControlAction::Stop,
        source: ControlSource::DirectApi,
        authority_class: AuthorityClass::OperatorInstruction,
    };
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let prepared = runtime
        .prepare_runtime_control(&mutation, key.clone(), invocation)
        .await
        .unwrap();
    let target = prepared
        .command
        .cancellation_targets()
        .iter()
        .find(|target| target.target_kind == ControlCancellationKind::Run)
        .unwrap()
        .clone();
    assert_eq!(target.target_identity, "legacy-run-with-no-handle");
    assert!(target.target_generation["runtime_lease_id"].is_null());
    assert!(target.target_generation["activation_id"].is_null());
    assert!(target.target_generation["source_message_id"].is_null());
    let receipt = mutation.commit_control(&prepared).await.unwrap();
    drop(mutation);
    tokio::time::timeout(
        Duration::from_secs(5),
        runtime.inner.control_cancellations.drain(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        receipt.outcome.aborted_run_id.as_deref(),
        Some("legacy-run-with-no-handle")
    );
    assert_eq!(
        runtime.agent_state().await.unwrap().status,
        AgentStatus::Stopped
    );
    let obligation = runtime
        .inner
        .runtime_db
        .control_obligation(&key, &target)
        .unwrap()
        .unwrap();
    assert_eq!(
        obligation.state,
        crate::runtime_db::control_transition::ControlObligationState::NeedsAttention
    );
    assert_eq!(
        obligation.completion_evidence.as_ref().unwrap()["physical_completion_proven"],
        false
    );
}
