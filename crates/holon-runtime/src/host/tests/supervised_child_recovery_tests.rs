#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_bootstrap_keeps_interrupted_supervised_child_active() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent_agent_id = config.default_agent_id.clone();
    let original_parent = host.default_runtime().await.unwrap();
    crate::runtime::tests::support::persist_task_transition(
        &original_parent,
        &TaskRecord {
            id: "task-1".into(),
            agent_id: parent_agent_id.clone(),
            kind: crate::types::TaskKind::SubagentTask,
            status: TaskStatus::Interrupted,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("delegated child".into()),
            detail: Some(serde_json::json!({
                "child_agent_id": "child_test",
                "task_status": "interrupted",
            })),
            recovery: None,
        },
        "interrupted_child_original_task_fixture",
    )
    .await
    .unwrap();

    let child = AgentIdentityRecord::new(
        "child_test",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_agent_id.clone()),
        Some("task-1".into()),
    );
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let child_storage = host.agent_storage("child_test").unwrap();
    let mut child_state = AgentState::new("child_test");
    child_state.status = AgentStatus::AwaitingTask;
    child_storage.write_agent_for_fixture(&child_state).unwrap();
    child_storage
        .append_task(&TaskRecord {
            id: "child-task-1".into(),
            agent_id: "child_test".into(),
            kind: crate::types::TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("child task".into()),
            detail: Some(serde_json::json!({ "wait_policy": "blocking" })),
            recovery: None,
        })
        .unwrap();

    assert!(
        !host
            .inner
            .runtimes
            .read()
            .await
            .agents
            .contains_key("child_test"),
        "the original child remains a cold inspection fixture"
    );
    drop(original_parent);
    host.shutdown().await.unwrap();
    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let runtime = restarted.default_runtime().await.unwrap();
    let identity = restarted
        .agent_identity_record("child_test")
        .unwrap()
        .expect("child identity should remain present");
    assert_eq!(identity.status, AgentRegistryStatus::Active);
    assert!(restarted.agent_data_dir("child_test").exists());
    let snapshot = runtime.task_status_snapshot("task-1").await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Interrupted);
    assert_eq!(snapshot.child_agent_id.as_deref(), Some("child_test"));
    assert!(snapshot.child_observability.is_some());
    let summary = runtime.agent_summary().await.unwrap();
    assert_eq!(summary.active_children.len(), 1);
    assert_eq!(summary.active_children[0].identity.agent_id, "child_test");
}

fn seed_supervised_child_terminal(host: &RuntimeHost, task_id: &str, child_id: &str) {
    use crate::domain::execution_protocol::*;
    let identity = host.agent_identity_record(child_id).unwrap().unwrap();
    let relations = crate::runtime_db::agent_relations::supervised_creation_records(
        &identity,
        identity.parent_agent_id.as_deref().unwrap(),
        task_id,
        None,
    );
    host.runtime_db()
        .transaction(|tx| {
            crate::runtime_db::agent_relations::upsert_canonical_record_set_tx(tx, &relations)
        })
        .unwrap();
    let storage = host.agent_storage(child_id).unwrap();
    let state = storage.read_agent().unwrap().unwrap();
    let terminal = state.last_turn_terminal.as_ref().unwrap();
    let mut source = crate::types::MessageEnvelope::new(
        child_id,
        crate::types::MessageKind::InternalFollowup,
        crate::types::MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        crate::types::MessageBody::Text {
            text: "original delegated input".into(),
        },
    );
    source.turn_id = Some(terminal.turn_id.clone());
    source.metadata = Some(json!({
        "parent_agent_id": identity.parent_agent_id,
        "supervision_task_id": task_id,
        "child_agent_id": child_id,
        "parent_supervised": true,
    }));
    storage.append_message(&source).unwrap();
    let mut turn = crate::types::TurnRecord::new(child_id, &terminal.turn_id, terminal.turn_index);
    let mut summary = crate::types::TurnTerminalSummary::from_terminal(terminal);
    summary.reason = terminal.last_assistant_message.clone();
    turn.terminal = Some(summary);
    turn.input_message_ids = vec![source.id.clone()];
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&source));
    turn.owner = Some(crate::types::TurnOwner::Conversation {
        interaction_id: terminal.turn_id.clone(),
    });
    host.runtime_db().turn_records().upsert(&turn).unwrap();
    let attempt_id = format!("activation:message:{}", source.id);
    let outcome_id = format!("outcome:{attempt_id}");
    let authority = host
        .runtime_db()
        .transitions()
        .load_execution_authority_fences(child_id)
        .unwrap();
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: attempt_id.clone(),
        agent_id: child_id.into(),
        source_message_id: Some(source.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::InternalFollowup {
                message_id: source.id,
            },
            generation: 1,
        },
        binding: ExecutionBinding::Conversation {
            interaction_id: terminal.turn_id.clone(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Task,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: authority.agent_control_revision,
            host_registry_revision: authority.host_registry_revision,
        },
        state: ExecutionAttemptState::Settled,
        run_id: None,
        turn_id: Some(terminal.turn_id.clone()),
        recovery_of_attempt_id: None,
        terminal_outcome_id: Some(outcome_id.clone()),
        admitted_at: Utc::now().to_rfc3339(),
        terminal_at: Some(Utc::now().to_rfc3339()),
    };
    let mut execution = ExecutionProtocolState::empty(child_id);
    execution.attempts.insert(attempt_id.clone(), attempt);
    execution.outcomes.insert(
        outcome_id.clone(),
        ExecutionOutcomeRecord {
            outcome_id,
            attempt_id,
            outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
            created_at: Utc::now().to_rfc3339(),
        },
    );
    host.runtime_db()
        .transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &execution))
        .unwrap();
}

fn source_bound_invocation_fixture() -> (tempfile::TempDir, RuntimeHost, TaskRecord) {
    let (home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    let child_id = "source-bound-child";
    let task = TaskRecord {
        id: "task-source-bound".into(),
        agent_id: parent_id.clone(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        recovery: None,
        detail: Some(
            json!({"created_new_subagent":true,"child_agent_id":child_id,
                "target":{"kind":"child_agent","agent_id":child_id,"incarnation":1}}),
        ),
    };
    let identity = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id),
        Some(task.id.clone()),
    );
    host.append_agent_identity(&identity).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    let storage = host.agent_storage(child_id).unwrap();
    let mut state = AgentState::new(child_id);
    state.turn_index = 1;
    state.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
        turn_id: "original-source-turn".into(),
        turn_index: 1,
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: Some("original-source-result".into()),
        no_brief_reason: None,
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    });
    storage.write_agent_for_fixture(&state).unwrap();
    seed_supervised_child_terminal(&host, &task.id, child_id);
    (home, host, task)
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn invocation_canonical_turn_requires_assignment_but_not_hint() {
    let (_home, host, task) = source_bound_invocation_fixture();
    let child_id = "source-bound-child";
    let execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(child_id)
        .unwrap()
        .unwrap();
    let mut attempt = execution.attempts.values().next().unwrap().clone();
    let expected_turn_id = attempt.turn_id.take().unwrap();
    let evidence = host
        .invocation_terminal_evidence_for_turn(child_id, &task.id, &execution, &attempt)
        .unwrap()
        .unwrap();
    assert_eq!(evidence.turn_id.as_deref(), Some(expected_turn_id.as_str()));
    assert_eq!(evidence.text, "original-source-result");
    assert_eq!(evidence.status, TaskStatus::Completed);

    // A still-present hint must never replace a missing owning assignment.
    attempt.turn_id = Some(expected_turn_id);
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "DELETE FROM conversation_input_assignments WHERE message_id = ?1",
                [attempt.source_message_id.as_deref().unwrap()],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(host
        .invocation_terminal_evidence_for_turn(child_id, &task.id, &execution, &attempt)
        .unwrap()
        .is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn invocation_canonical_turn_rejects_conflicting_evidence() {
    for mutation in [
        "hint",
        "membership",
        "agent",
        "owner",
        "trigger",
        "replay",
        "activation",
        "terminal",
        "assignment_agent",
        "assignment_turn",
    ] {
        let (_home, host, task) = source_bound_invocation_fixture();
        let child_id = "source-bound-child";
        let execution = host
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(child_id)
            .unwrap()
            .unwrap();
        let mut attempt = execution.attempts.values().next().unwrap().clone();
        let turn_id = attempt.turn_id.clone().unwrap();
        let turn = host
            .runtime_db()
            .turn_records()
            .by_id(Some(child_id), &turn_id)
            .unwrap()
            .unwrap();
        let mut payload = serde_json::to_value(turn).unwrap();
        match mutation {
            "hint" => attempt.turn_id = Some("unrelated-turn".into()),
            "membership" => payload["input_message_ids"] = json!([]),
            "agent" => payload["agent_id"] = json!("foreign-agent"),
            "owner" => {
                payload["owner"] = json!({"kind":"agent_lifecycle","agent_id":child_id});
            }
            "trigger" => payload["trigger"]["message_id"] = json!("unrelated-message"),
            "replay" => {
                payload["replay"] = json!({
                    "source_message_id": attempt.source_message_id,
                    "source_turn_id": "unrelated-replay-turn",
                    "reason": "interrupted_queue_claim_reentry"
                });
            }
            "activation" => {
                payload["idle_input_batch"] = json!({
                    "anchor_message_id": attempt.source_message_id,
                    "activation_id": "foreign-activation",
                    "sender_agent_id": "",
                    "cutoff": Utc::now(),
                    "max_items": 1,
                    "max_bytes": 1,
                    "rendered_bytes": 0,
                    "items": []
                });
            }
            "terminal" => payload["terminal"] = Value::Null,
            "assignment_agent" | "assignment_turn" => {}
            _ => unreachable!(),
        }
        host.runtime_db()
            .transaction(|tx| {
                // Independent corrupt evidence, not legal runtime rewinds.
                tx.execute(
                    "UPDATE turn_records SET payload_json = ?1 WHERE turn_id = ?2",
                    rusqlite::params![serde_json::to_string(&payload)?, turn_id],
                )?;
                if mutation == "assignment_agent" {
                    tx.execute(
                        "UPDATE conversation_input_assignments SET agent_id = 'foreign-agent'
                             WHERE message_id = ?1",
                        [attempt.source_message_id.as_deref().unwrap()],
                    )?;
                } else if mutation == "assignment_turn" {
                    tx.execute(
                        "UPDATE conversation_input_assignments SET turn_id = 'missing-turn'
                             WHERE message_id = ?1",
                        [attempt.source_message_id.as_deref().unwrap()],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        assert!(
            host.invocation_terminal_evidence_for_turn(child_id, &task.id, &execution, &attempt,)
                .is_err(),
            "accepted conflicting {mutation}"
        );
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_terminal_observability_excludes_later_activity() {
    let (_home, host, task) = source_bound_invocation_fixture();
    let child_id = "source-bound-child";
    let storage = host.agent_storage(child_id).unwrap();
    for (turn_id, kind, text) in [
        (
            "original-source-turn",
            crate::types::BriefKind::Ack,
            "original progress",
        ),
        ("later-turn", crate::types::BriefKind::Ack, "later progress"),
        (
            "later-turn",
            crate::types::BriefKind::Result,
            "later result",
        ),
    ] {
        let mut brief = crate::types::BriefRecord::new(child_id, kind, text, None, None);
        brief.turn_id = Some(turn_id.into());
        storage.append_brief(&brief).unwrap();
    }
    let mut state = storage.read_agent().unwrap().unwrap();
    state.turn_index = 2;
    state.last_turn_terminal.as_mut().unwrap().turn_id = "later-turn".into();
    state
        .last_turn_terminal
        .as_mut()
        .unwrap()
        .last_assistant_message = Some("later result".into());
    state
        .working_memory
        .current_working_memory
        .current_work_item_id = Some("later-work-item".into());
    state.working_memory.current_working_memory.work_summary = Some("later work".into());
    storage.write_agent_for_fixture(&state).unwrap();

    assert!(host.try_get_loaded_runtime(child_id).await.is_none());
    let ChildInvocationResolution::Ready(result) = host
        .resolve_supervised_invocation(&task, child_id, false)
        .await
        .unwrap()
    else {
        panic!("original invocation should be terminal");
    };
    let snapshot: crate::types::ChildAgentObservabilitySnapshot =
        serde_json::from_value(result.task_detail.unwrap()["child_observability"].clone()).unwrap();
    assert_eq!(snapshot.phase, crate::types::ChildAgentPhase::Terminal);
    assert_eq!(snapshot.current_work_item_id, None);
    assert_eq!(snapshot.work_summary, None);
    assert_eq!(
        snapshot.last_progress_brief.as_deref(),
        Some("original progress")
    );
    assert_eq!(
        snapshot.last_result_brief.as_deref(),
        Some("original-source-result")
    );
    assert!(host.try_get_loaded_runtime(child_id).await.is_none());
}
