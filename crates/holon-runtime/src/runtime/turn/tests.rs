use crate::provider::{ConversationMessage, ModelBlock, ProviderAttemptTimeline, ToolResultBlock};
use crate::tool::{
    spec::{ToolResultEnvelope, ToolResultStatus},
    ToolCall, ToolError,
};
use crate::types::{
    AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority, TurnTerminalCheckpointRecord,
};
use chrono::Utc;

use super::checkpoint::*;
use super::completion::*;
use super::context_management::*;
use super::execution::*;
use super::provider_attempt::*;
use super::*;
use holon_context::turn_local_projection::TurnLocalCheckpointMode;

#[test]
fn started_turn_uses_the_original_runtime_clock_sample() {
    let mut state = crate::types::AgentState::new("clock-test");
    state.current_turn_id = Some("started-turn".into());
    let at = "2024-01-01T00:00:00Z".parse().unwrap();
    let record = RuntimeHandle::build_started_turn_record(&state, None, None, at).unwrap();
    assert_eq!(record.created_at, at);
    assert_eq!(record.turn_id, "started-turn");
}

#[test]
fn occupied_turn_hint_does_not_become_replay_provenance() {
    let mut state = crate::types::AgentState::new("clock-test");
    state.current_turn_id = Some("new-actual-turn".into());
    let mut message = MessageEnvelope::new(
        "clock-test",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "turn-hint-test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "a hint is not an actual input assignment".into(),
        },
    );
    message.turn_id = Some("occupied-unrelated-turn".into());
    let record =
        RuntimeHandle::build_started_turn_record(&state, Some(&message), None, Utc::now()).unwrap();
    assert_eq!(record.turn_id, "new-actual-turn");
    assert_eq!(record.input_message_ids, vec![message.id]);
    assert!(record.replay.is_none());
}

#[tokio::test]
async fn provider_and_reducer_terminals_keep_the_runtime_clock_and_durable_terminal() {
    use crate::runtime::{
        scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor},
        tests::support::LifecycleHarness,
    };

    for kind in [
        TurnTerminalKind::DeferredToFallback,
        TurnTerminalKind::Completed,
        TurnTerminalKind::Aborted,
    ] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        runtime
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
                    text: "terminal clock regression".into(),
                },
            ))
            .await
            .unwrap();
        let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(runtime)
            .poll()
            .await
            .unwrap()
        else {
            panic!("the terminal clock source must be claimed");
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
            .await
            .unwrap();
        harness
            .clock()
            .advance(std::time::Duration::from_secs(366 * 24 * 60 * 60));
        let at = harness.now();
        let no_brief_reason = match kind {
            TurnTerminalKind::Completed => Some(TurnNoBriefReason::ToolOnlyWait),
            TurnTerminalKind::Aborted => Some(TurnNoBriefReason::Aborted),
            _ => None,
        };
        // Provider failures settle with their Brief in the queue transaction.
        let persist = kind != TurnTerminalKind::DeferredToFallback;
        let terminal = runtime
            .persist_turn_terminal_record(kind, None, no_brief_reason, 0, None, persist)
            .await
            .unwrap();
        assert_eq!(terminal.completed_at, at);
        if persist {
            let stored = runtime
                .storage()
                .read_turn_by_id(&terminal.turn_id)
                .unwrap()
                .unwrap();
            assert_eq!(
                stored.terminal.as_ref(),
                Some(&TurnTerminalSummary::from_terminal(&terminal)),
                "terminal persistence must not silently retain a nonterminal Turn"
            );
        }
        let reducer = runtime
            .build_reducer_only_terminal_transition("reducer_only/clock_test", false)
            .await
            .unwrap();
        assert_eq!(reducer.terminal.completed_at, at);
        assert_eq!(
            reducer.turn_record.terminal.as_ref(),
            Some(&TurnTerminalSummary::from_terminal(&reducer.terminal))
        );
    }
}

#[tokio::test]
async fn persist_turn_record_uses_turn_id_not_numeric_sequence_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        std::sync::Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        crate::runtime::tests::support::context_config(),
    )
    .unwrap();
    let turn_id = "turn-owned";
    let turn_index = 7;

    let mut owned_message = MessageEnvelope::new(
        "default",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        crate::types::MessageBody::Text {
            text: "owned input".into(),
        },
    );
    owned_message.turn_id = Some(turn_id.into());
    owned_message.message_seq = Some(99);
    let owned_message = runtime.enqueue(owned_message).await.unwrap();

    let mut colliding_message = owned_message.clone();
    colliding_message.id = "message-collision".into();
    colliding_message.turn_id = Some("turn-other".into());
    colliding_message.message_seq = Some(turn_index);

    let mut missing_turn_message = owned_message.clone();
    missing_turn_message.id = "message-missing-turn".into();
    missing_turn_message.turn_id = None;
    missing_turn_message.message_seq = Some(turn_index);
    for message in [colliding_message, missing_turn_message] {
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let prepared = crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::message(
            mutation.input_evidence_scope(),
            crate::ids::audit_event_id(),
            message.created_at,
            message,
            Vec::new(),
        )
        .unwrap();
        mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .unwrap();
    }

    let owned_tool = crate::types::ToolExecutionRecord {
        id: "tool-owned".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 99,
        turn_id: Some(turn_id.into()),
        tool_name: "ExecCommand".into(),
        created_at: Utc::now(),
        completed_at: Some(Utc::now()),
        duration_ms: 1,
        authority_class: crate::types::AuthorityClass::RuntimeInstruction,
        status: crate::types::ToolExecutionStatus::Success,
        input: serde_json::json!({}),
        output: serde_json::json!({}),
        summary: "owned".into(),
        call_binding: None,
        invocation_surface: None,
    };
    runtime
        .persist_tool_execution_evidence(&owned_tool)
        .await
        .unwrap();
    let mut colliding_tool = owned_tool.clone();
    colliding_tool.id = "tool-collision".into();
    colliding_tool.turn_index = turn_index;
    colliding_tool.turn_id = Some("turn-other".into());
    runtime
        .persist_tool_execution_evidence(&colliding_tool)
        .await
        .unwrap();

    let owned_work = runtime
        .create_work_item("owned completion".into(), None, None, Vec::new())
        .await
        .unwrap();
    let other_work = runtime
        .create_work_item("colliding completion".into(), None, None, Vec::new())
        .await
        .unwrap();
    let mut owned_brief = crate::types::BriefRecord::new(
        "default",
        BriefKind::Result,
        "owned result",
        Some(owned_message.id.clone()),
        None,
    );
    owned_brief.id = "brief-owned".into();
    owned_brief.turn_index = Some(99);
    owned_brief.turn_id = Some(turn_id.into());
    owned_brief.work_item_id = Some(owned_work.id.clone());
    runtime.persist_brief(&owned_brief).await.unwrap();
    let mut colliding_brief = owned_brief.clone();
    colliding_brief.id = "brief-collision".into();
    colliding_brief.turn_index = Some(turn_index);
    colliding_brief.turn_id = Some("turn-other".into());
    colliding_brief.work_item_id = Some(other_work.id.clone());
    runtime.persist_brief(&colliding_brief).await.unwrap();

    // This assembler fixture has no scheduler dispatch. Acquire the exact
    // Turn's Wait relation through the named owner preparation seam.
    {
        let mut request = crate::runtime::resident_work::WorkCaptureRequest::current();
        request.include_live = false;
        request.nonopen_limit = 0;
        request.required_turn_ids.insert(turn_id.into());
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation.prepare_owner_work_request(&request).await.unwrap();
    }

    runtime
        .persist_turn_record(&TurnTerminalRecord {
            turn_id: turn_id.into(),
            turn_index,
            kind: TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 1,
        })
        .await
        .unwrap();

    let record = runtime
        .storage()
        .read_recent_turns(1)
        .unwrap()
        .pop()
        .expect("persisted turn");
    assert_eq!(record.input_message_ids, vec![owned_message.id.clone()]);
    assert_eq!(
        record.trigger.and_then(|trigger| trigger.message_id),
        Some(owned_message.id)
    );
    assert_eq!(record.tool_execution_ids, vec![owned_tool.id]);
    assert_eq!(record.produced_brief_ids, vec![owned_brief.id]);
    assert_eq!(record.completed_work_item_ids, vec![owned_work.id]);
}

#[test]
fn turn_record_identity_is_immutable_after_first_persist() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        std::sync::Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        crate::runtime::tests::support::context_config(),
    )
    .unwrap();
    let mut initial = crate::types::TurnRecord::new("default", "turn-immutable", 7);
    initial.run_id = Some("run-original".into());
    initial.current_work_item_id = Some("work-original".into());
    initial.replay = Some(crate::types::TurnReplayProvenance {
        source_message_id: "message-original".into(),
        source_turn_id: "turn-original".into(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: None,
    });
    runtime.storage().append_turn(&initial).unwrap();

    let mut terminal_update = initial.clone();
    let terminal = crate::types::TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: Utc::now(),
        duration_ms: 5,
    };
    terminal_update.terminal = Some(terminal.clone());
    terminal_update
        .replay
        .as_mut()
        .expect("replay provenance")
        .prior_terminal = Some(terminal);
    runtime.storage().append_turn(&terminal_update).unwrap();

    let mut conflicting = terminal_update.clone();
    conflicting
        .replay
        .as_mut()
        .expect("replay provenance")
        .reason = "conflicting-replay-reason".into();
    let error = runtime.storage().append_turn(&conflicting).unwrap_err();
    let conflict = error
        .downcast_ref::<crate::runtime_db::RuntimeStateTransitionConflict>()
        .expect("turn identity conflict should be typed");
    assert_eq!(conflict.domain(), "turn identity");
    assert_eq!(conflict.record_id(), "turn-immutable");

    assert_eq!(
        runtime.storage().read_turn_by_id("turn-immutable").unwrap(),
        Some(terminal_update)
    );
}

// Keep the source's first write, actual assignment and owner publication on
// the production seams; this lower-level assembler test does not claim a run.
fn prepare_replay_assembler_source<'a>(
    runtime: &'a RuntimeHandle,
) -> std::pin::Pin<
    Box<
        dyn std::future::Future<
                Output = (
                    crate::types::WorkItemRecord,
                    MessageEnvelope,
                    crate::types::TurnRecord,
                ),
            > + Send
            + 'a,
    >,
> {
    Box::pin(async move {
        use crate::runtime_db::prepared_input_evidence::PreparedInputEvidence;
        let work = runtime
            .create_work_item("replay source ownership".into(), None, None, Vec::new())
            .await
            .unwrap();
        let mut source_message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "resume after interrupted claim".into(),
            },
        );
        source_message.id = "message-replay-source".into();
        source_message.turn_id = Some("turn-replay-source".into());
        {
            let mut mutation = runtime.begin_mutation().await.unwrap();
            let prepared = PreparedInputEvidence::message(
                mutation.input_evidence_scope(),
                crate::ids::audit_event_id(),
                source_message.created_at,
                source_message.clone(),
                Vec::new(),
            )
            .unwrap();
            mutation
                .commit_prepared_evidence(prepared, None)
                .await
                .unwrap();
        }
        let source_message = runtime
            .storage()
            .read_message_by_id(&source_message.id)
            .unwrap()
            .unwrap();
        assert!(source_message.message_seq.is_some_and(|seq| seq > 0));
        let mut source_turn = crate::types::TurnRecord::new("default", "turn-replay-source", 4);
        source_turn.current_work_item_id = Some(work.id.clone());
        source_turn
            .input_message_ids
            .push(source_message.id.clone());
        source_turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
            &source_message,
        ));
        source_turn.terminal = Some(crate::types::TurnTerminalSummary {
            kind: TurnTerminalKind::Aborted,
            reason: Some("runtime_restart".into()),
            no_brief_reason: None,
            completed_at: Utc::now(),
            duration_ms: 10,
        });
        {
            let mut mutation = runtime.begin_mutation().await.unwrap();
            let prepared = PreparedInputEvidence::turn(
                mutation.input_evidence_scope(),
                crate::ids::audit_event_id(),
                source_turn.created_at,
                source_turn,
            )
            .unwrap();
            mutation
                .commit_prepared_evidence(prepared, None)
                .await
                .unwrap();
            mutation.state.current_work_item_id = Some(work.id.clone());
            mutation.state.turn_index = 4;
            mutation.persist_state(runtime.storage()).await.unwrap();
        }
        let source_turn = runtime
            .storage()
            .read_turn_by_id("turn-replay-source")
            .unwrap()
            .unwrap();
        (work, source_message, source_turn)
    })
}

#[tokio::test]
async fn replay_persists_a_new_turn_with_source_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        std::sync::Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        crate::runtime::tests::support::context_config(),
    )
    .unwrap();
    let (work, source_message, source_turn) = prepare_replay_assembler_source(&runtime).await;
    runtime
        .begin_interactive_turn(Some(&source_message), None, None)
        .await
        .unwrap();
    let state = runtime.agent_state().await.unwrap();
    let replay_turn_id = state.current_turn_id.clone().unwrap();
    assert_ne!(replay_turn_id, source_turn.turn_id);
    assert_eq!(state.turn_index, 5);
    assert_eq!(
        state
            .current_execution_binding
            .as_ref()
            .unwrap()
            .source_message_id,
        source_message.id
    );

    runtime
        .persist_turn_record(&TurnTerminalRecord {
            turn_id: replay_turn_id.clone(),
            turn_index: 5,
            kind: TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 20,
        })
        .await
        .unwrap();

    assert_eq!(
        runtime
            .storage()
            .read_turn_by_id("turn-replay-source")
            .unwrap(),
        Some(source_turn.clone()),
        "replay must not overwrite the historical source turn"
    );
    let replay = runtime
        .storage()
        .read_turn_by_id(&replay_turn_id)
        .unwrap()
        .expect("replay attempt turn");
    assert_eq!(replay.turn_id, replay_turn_id);
    assert_eq!(
        replay.current_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
    assert_eq!(
        replay
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.as_deref()),
        Some(source_message.id.as_str())
    );
    assert_eq!(
        replay.replay,
        Some(crate::types::TurnReplayProvenance {
            source_message_id: source_message.id,
            source_turn_id: source_turn.turn_id,
            reason: "interrupted_queue_claim_reentry".into(),
            prior_terminal: source_turn.terminal,
        })
    );
}

#[test]
fn truncated_mutation_recovery_hint_is_tool_specific() {
    let apply_patch = truncated_mutation_recovery_hint("ApplyPatch");
    assert!(apply_patch.contains("previous ApplyPatch mutation"));
    assert!(apply_patch.contains("huge patch"));
    assert!(apply_patch.contains("bounded ExecCommand/scripted rewrite"));

    let work_item = truncated_mutation_recovery_hint("CreateWorkItem");
    assert!(work_item.contains("oversized tool call"));
    assert!(work_item.contains("complete smaller tool call"));
    assert!(!work_item.contains("huge patch"));
    assert!(!work_item.contains("ExecCommand/scripted rewrite"));
}

#[test]
fn tool_audit_input_redacts_sensitive_values_and_truncates_long_strings() {
    let call = ToolCall {
        id: "call-audit".into(),
        name: "GenerateImage".into(),
        input: serde_json::json!({
            "prompt": "x".repeat(5_000),
            "api_key": "super-secret",
            "nested": {"authorization": "Bearer secret", "size": "1024x1024"}
        }),
    };

    let input = tool_audit_input_field(&call).expect("audit input");

    assert_eq!(input["api_key"], "[REDACTED]");
    assert_eq!(input["nested"]["authorization"], "[REDACTED]");
    assert_eq!(input["nested"]["size"], "1024x1024");
    assert_eq!(
        input["prompt"].as_str().expect("prompt").chars().count(),
        TOOL_AUDIT_INPUT_STRING_LIMIT
    );
}

#[test]
fn tool_audit_input_replaces_apply_patch_body_with_a_bounded_preview() {
    let patch = format!(
        "*** Begin Patch\n*** Add File: large.txt\n+{}\n*** End Patch\n",
        "x".repeat(10_000)
    );
    let call = ToolCall {
        id: "call-patch".into(),
        name: crate::tool::names::APPLY_PATCH.into(),
        input: Value::String(patch.clone()),
    };

    let input = tool_audit_input_field(&call).expect("audit input");

    assert_eq!(input["bytes"], patch.len() as u64);
    assert_eq!(input["truncated"], true);
    assert!(
        input["preview"].as_str().expect("preview").chars().count()
            <= TOOL_AUDIT_INPUT_PREVIEW_LIMIT
    );
    assert!(input.get("output").is_none());
}

#[test]
fn normalize_provider_attempt_timing_backfills_missing_attempt_timing() {
    fn attempt(attempt: usize) -> crate::provider::ProviderAttemptRecord {
        crate::provider::ProviderAttemptRecord {
            provider: "test".into(),
            model_ref: "test/model".into(),
            attempt,
            max_attempts: 2,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            failure_kind: None,
            disposition: None,
            outcome: crate::provider::ProviderAttemptOutcome::Succeeded,
            advanced_to_fallback: false,
            backoff_ms: None,
            backoff_source: None,
            token_usage: None,
            cache_usage: None,
            normalized_token_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            provider_http_trace_id: None,
            transport_timeline: None,
            transport_diagnostics: None,
            transport: None,
            served_service_tier: None,
        }
    }

    let started_at = Utc::now();
    let completed_at = started_at + chrono::Duration::milliseconds(42);
    let single = ProviderAttemptTimeline {
        attempts: vec![attempt(1)],
        requested_model_ref: "test/model".into(),
        active_model_ref: None,
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };
    let single = normalize_provider_attempt_timing(single.into(), started_at, completed_at, 42)
        .expect("single-attempt timeline");

    assert_eq!(single.attempts[0].started_at, Some(started_at));
    assert_eq!(single.attempts[0].completed_at, Some(completed_at));
    assert_eq!(single.attempts[0].duration_ms, Some(42));

    let multiple = ProviderAttemptTimeline {
        attempts: vec![attempt(1), attempt(2)],
        requested_model_ref: "test/model".into(),
        active_model_ref: None,
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };
    let multiple = normalize_provider_attempt_timing(multiple.into(), started_at, completed_at, 42)
        .expect("multi-attempt timeline");

    for attempt in &multiple.attempts {
        assert_eq!(attempt.started_at, None);
        assert_eq!(attempt.completed_at, None);
        assert_eq!(attempt.duration_ms, None);
    }
}

#[test]
fn provider_recovery_delay_is_bounded_exponential_and_lineage_seeded() {
    let first = provider_recovery_delay_ms(0, "lineage-a:model");
    let second = provider_recovery_delay_ms(1, "lineage-a:model");
    let capped = provider_recovery_delay_ms(usize::MAX, "lineage-a:model");

    assert!((crate::provider::PROVIDER_RECOVERY_BASE_BACKOFF_MS
        ..crate::provider::PROVIDER_RECOVERY_BASE_BACKOFF_MS * 5 / 4)
        .contains(&first));
    assert!((crate::provider::PROVIDER_RECOVERY_BASE_BACKOFF_MS * 2
        ..crate::provider::PROVIDER_RECOVERY_BASE_BACKOFF_MS * 5 / 2)
        .contains(&second));
    assert_eq!(capped, crate::provider::PROVIDER_RECOVERY_MAX_BACKOFF_MS);
    assert_eq!(
        first,
        provider_recovery_delay_ms(0, "lineage-a:model"),
        "the same lineage must retain deterministic jitter"
    );
}

#[test]
fn checkpoint_state_resumes_only_from_structured_terminal_checkpoint() {
    let structured_terminal = TurnTerminalRecord {
        turn_id: "test-turn".into(),
        turn_index: 7,
        kind: TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: Some("ordinary final text without checkpoint keywords".into()),
        no_brief_reason: None,
        checkpoint: Some(TurnTerminalCheckpointRecord {
            request_id: "checkpoint-7".into(),
            requested_at_round: 3,
            response_round: Some(4),
            source_turn_index: Some(7),
            text: "结构化 checkpoint：继续修复 issue。".into(),
            checkpoint_anchor_generation: 2,
            current_anchor_generation: 5,
        }),
        completed_at: chrono::Utc::now(),
        duration_ms: 10,
    };

    let state = checkpoint_state_from_last_terminal(Some(&structured_terminal));
    assert!(!state.operator_delivery_pending(), "case=structured");
    let latest = state
        .latest
        .expect("case=structured: checkpoint should seed latest state");
    assert_eq!(latest.request_id, "checkpoint-7", "case=structured");
    assert_eq!(latest.requested_at_round, 3, "case=structured");
    assert_eq!(latest.response_round, None, "case=structured");
    assert_eq!(latest.source_turn_index, Some(7), "case=structured");
    assert_eq!(latest.anchor_generation, 2, "case=structured");
    assert_eq!(state.anchor_generation, 5, "case=structured");
    assert!(latest.text.contains("结构化 checkpoint"), "case=structured");

    let unstructured_terminal = TurnTerminalRecord {
        last_assistant_message: Some(
            "Progress checkpoint:\n\n- current user goal: fix issue\n- next goal-aligned action: apply patch"
                .into(),
        ),
        checkpoint: None,
        ..structured_terminal
    };
    assert!(
        checkpoint_state_from_last_terminal(Some(&unstructured_terminal))
            .latest
            .is_none(),
        "case=unstructured_text_ignored"
    );
}

fn checkpoint_state_with_latest(
    text: &str,
    response_round: usize,
    anchor_generation: u64,
) -> TurnLocalCheckpointState {
    let mut state = TurnLocalCheckpointState::default();
    state.latest = Some(TurnLocalCheckpointRecord {
        request_id: format!("req-{response_round}"),
        requested_at_round: response_round,
        response_round: Some(response_round),
        source_turn_index: None,
        mode: TurnLocalCheckpointMode::Full,
        text: text.to_string(),
        anchor_generation,
    });
    state.anchor_generation = anchor_generation;
    state
}

#[test]
fn terminal_checkpoint_from_state_preserves_anchor_generations_and_source_turn() {
    let mut state = checkpoint_state_with_latest("结构化 checkpoint", 4, 2);
    state.anchor_generation = 5;
    let checkpoint = terminal_checkpoint_from_state(&state, 9).expect("case=fallback_turn_index");
    assert_eq!(checkpoint.request_id, "req-4", "case=fallback_turn_index");
    assert_eq!(
        checkpoint.response_round,
        Some(4),
        "case=fallback_turn_index"
    );
    assert_eq!(
        checkpoint.source_turn_index,
        Some(9),
        "case=fallback_turn_index"
    );
    assert_eq!(
        checkpoint.text, "结构化 checkpoint",
        "case=fallback_turn_index"
    );
    assert_eq!(
        checkpoint.checkpoint_anchor_generation, 2,
        "case=fallback_turn_index"
    );
    assert_eq!(
        checkpoint.current_anchor_generation, 5,
        "case=fallback_turn_index"
    );

    state.latest.as_mut().unwrap().source_turn_index = Some(7);
    let preserved = terminal_checkpoint_from_state(&state, 9).expect("case=existing_source_turn");
    assert_eq!(
        preserved.source_turn_index,
        Some(7),
        "case=existing_source_turn"
    );
}

#[test]
fn completion_report_texts_by_tool_id_cases() {
    let tool_use = |id: &str, name: &str, input: serde_json::Value| ModelBlock::ToolUse {
        id: id.to_string(),
        name: name.to_string(),
        input,
        kind: crate::provider::ModelToolCallKind::Function,
        provider_data: None,
    };
    let text = |t: &str| ModelBlock::Text {
        text: t.to_string(),
    };
    let citation_one = crate::types::Citation {
        url: "https://example.com/one".to_string(),
        title: Some("One".to_string()),
    };

    let cases: Vec<(
        &str,
        Vec<ModelBlock>,
        Vec<(&str, &str, Vec<crate::types::Citation>)>,
    )> = vec![
        (
            "text_before_complete",
            vec![
                text("This is the completion report."),
                tool_use(
                    "call_cw1",
                    "CompleteWorkItem",
                    serde_json::json!({"work_item_id": "work_123"}),
                ),
            ],
            vec![("call_cw1", "This is the completion report.", vec![])],
        ),
        (
            "skips_thinking",
            vec![
                text("Report text."),
                ModelBlock::Thinking {
                    text: "internal reasoning".to_string(),
                    signature: "sig1".to_string(),
                },
                tool_use(
                    "call_cw2",
                    "CompleteWorkItem",
                    serde_json::json!({"work_item_id": "work_456"}),
                ),
            ],
            vec![("call_cw2", "Report text.", vec![])],
        ),
        (
            "captures_and_deduplicates_citations",
            vec![
                text("Report text."),
                ModelBlock::Citations {
                    citations: vec![
                        citation_one.clone(),
                        crate::types::Citation {
                            url: "https://example.com/one".to_string(),
                            title: Some("Duplicate".to_string()),
                        },
                    ],
                },
                tool_use(
                    "call_citations",
                    "CompleteWorkItem",
                    serde_json::json!({"work_item_id": "work_456"}),
                ),
            ],
            vec![("call_citations", "Report text.", vec![citation_one])],
        ),
        (
            "clears_pending_on_non_complete_tool",
            vec![
                text("Some analysis text."),
                tool_use(
                    "call_exec",
                    "ExecCommand",
                    serde_json::json!({"cmd": "echo hi"}),
                ),
                text("Completion report."),
                tool_use(
                    "call_cw3",
                    "CompleteWorkItem",
                    serde_json::json!({"work_item_id": "work_789"}),
                ),
            ],
            vec![("call_cw3", "Completion report.", vec![])],
        ),
        (
            "multiple_complete_work_items",
            vec![
                text("First report."),
                tool_use(
                    "call_cw_a",
                    "CompleteWorkItem",
                    serde_json::json!({"work_item_id": "work_a"}),
                ),
                text("Second report."),
                tool_use(
                    "call_cw_b",
                    "CompleteWorkItem",
                    serde_json::json!({"work_item_id": "work_b"}),
                ),
            ],
            vec![
                ("call_cw_a", "First report.", vec![]),
                ("call_cw_b", "Second report.", vec![]),
            ],
        ),
        (
            "empty_when_no_text_precedes",
            vec![tool_use(
                "call_cw_empty",
                "CompleteWorkItem",
                serde_json::json!({"work_item_id": "work_x"}),
            )],
            vec![("call_cw_empty", "", vec![])],
        ),
    ];

    for (case, blocks, expected) in cases {
        let reports = completion_report_texts_by_tool_id(&blocks);
        assert_eq!(reports.len(), expected.len(), "case={case}");
        for (actual, (exp_id, exp_text, exp_citations)) in reports.into_iter().zip(expected) {
            assert_eq!(actual.0, exp_id, "case={case}");
            assert_eq!(actual.1, exp_text, "case={case}");
            assert_eq!(actual.2, exp_citations, "case={case}");
        }
    }
}

fn test_tool_envelope(
    tool_name: &str,
    status: ToolResultStatus,
    result: Option<serde_json::Value>,
) -> ToolResultEnvelope {
    ToolResultEnvelope {
        tool_name: tool_name.to_string(),
        status,
        summary_text: None,
        input_coercion: None,
        result,
        error: None,
    }
}

#[test]
fn result_work_item_id_cases() {
    for (case, result, expected) in [
        (
            "nested_work_item_id",
            Some(serde_json::json!({"work_item": {"id": "work_abc123"}})),
            Some("work_abc123".to_string()),
        ),
        ("missing_result", None, None),
        (
            "missing_nested_path",
            Some(serde_json::json!({"other": "data"})),
            None,
        ),
    ] {
        let envelope = test_tool_envelope("CompleteWorkItem", ToolResultStatus::Success, result);
        assert_eq!(result_work_item_id(&envelope), expected, "case={case}");
    }
}

#[test]
fn envelope_completes_work_item_cases() {
    for (case, tool_name, status, result, expected) in [
        (
            "valid_completion",
            "CompleteWorkItem",
            ToolResultStatus::Success,
            Some(serde_json::json!({"completed_transition": true, "work_item": {"id": "work_1"}})),
            true,
        ),
        (
            "failed_status",
            "CompleteWorkItem",
            ToolResultStatus::Error,
            Some(serde_json::json!({"completed_transition": true})),
            false,
        ),
        (
            "wrong_tool",
            "UpdateWorkItem",
            ToolResultStatus::Success,
            Some(serde_json::json!({"completed_transition": true})),
            false,
        ),
        (
            "missing_transition",
            "CompleteWorkItem",
            ToolResultStatus::Success,
            Some(serde_json::json!({"work_item": {"id": "work_1"}})),
            false,
        ),
    ] {
        let envelope = test_tool_envelope(tool_name, status, result);
        assert_eq!(
            envelope_completes_work_item(&envelope),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn provider_lineage_failure_text_defaults_and_truncates() {
    for (case, input, expected) in [
        ("empty", "", "provider failed"),
        ("whitespace", "   ", "provider failed"),
        ("short", "connection timeout", "connection timeout"),
    ] {
        assert_eq!(
            provider_lineage_failure_text(input),
            expected,
            "case={case}"
        );
    }

    let long = "a".repeat(5000);
    let truncated = provider_lineage_failure_text(&long);
    assert!(
        truncated.ends_with("..."),
        "case=long_truncated: long text should end with ellipsis"
    );
    assert!(truncated.len() < long.len(), "case=long_truncated");
}

#[test]
fn provider_lineage_operator_message_cases() {
    for (case, model, side_effect_crossed, detail, expected_prefix, expected_clause) in [
        (
            "side_effect_crossed",
            "anthropic/claude-sonnet",
            true,
            "rate limited",
            "Queued recovery turn",
            "current turn stopped after the active provider lineage failed",
        ),
        (
            "no_side_effect",
            "openai/gpt-4",
            false,
            "context too long",
            "Queued fallback turn",
            "current turn stopped before provider output was accepted",
        ),
    ] {
        let msg = provider_lineage_operator_message(model, side_effect_crossed, detail);
        assert!(msg.starts_with(expected_prefix), "case={case}: {msg}");
        assert!(msg.contains(expected_clause), "case={case}: {msg}");
        assert!(msg.contains(model), "case={case}: {msg}");
        assert!(msg.contains(detail), "case={case}: {msg}");
    }
}

#[test]
fn append_completion_warning_cases() {
    let mut missing = test_tool_envelope(
        "CompleteWorkItem",
        ToolResultStatus::Success,
        Some(serde_json::json!({"ok": true})),
    );
    append_completion_warning(
        &mut missing,
        completion_report_warning("test_kind", "test message"),
    );
    let warnings = missing.result.as_ref().unwrap()["warnings"]
        .as_array()
        .unwrap();
    assert_eq!(warnings.len(), 1, "case=creates_array");
    assert_eq!(
        warnings[0].get("kind").and_then(Value::as_str),
        Some("test_kind"),
        "case=creates_array"
    );
    assert_eq!(
        warnings[0].get("message").and_then(Value::as_str),
        Some("test message"),
        "case=creates_array"
    );

    let mut existing = test_tool_envelope(
        "CompleteWorkItem",
        ToolResultStatus::Success,
        Some(serde_json::json!({
            "ok": true,
            "warnings": [{"kind": "existing", "message": "old"}]
        })),
    );
    append_completion_warning(
        &mut existing,
        completion_report_warning("new_kind", "new message"),
    );
    assert_eq!(
        existing.result.as_ref().unwrap()["warnings"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "case=appends_to_existing"
    );

    let mut no_result = test_tool_envelope("CompleteWorkItem", ToolResultStatus::Success, None);
    append_completion_warning(&mut no_result, completion_report_warning("test", "test"));
    assert!(no_result.result.is_none(), "case=noop_when_no_result");
}

#[test]
fn update_tool_result_block_content_in_and_out_of_bounds() {
    let mut blocks = vec![
        ToolResultBlock {
            tool_use_id: "call_1".to_string(),
            content: "original_1".to_string(),
            is_error: false,
            error: None,
        },
        ToolResultBlock {
            tool_use_id: "call_2".to_string(),
            content: "original_2".to_string(),
            is_error: false,
            error: None,
        },
    ];
    let envelope = test_tool_envelope(
        "CompleteWorkItem",
        ToolResultStatus::Success,
        Some(serde_json::json!({"completion_report_promoted": true})),
    );

    assert!(
        update_tool_result_block_content(1, &mut blocks, &envelope).is_ok(),
        "case=in_bounds"
    );
    assert_eq!(blocks[0].content, "original_1", "case=in_bounds");
    assert!(
        blocks[1].content.contains("completion_report_promoted"),
        "case=in_bounds"
    );

    let after_in_bounds = blocks[1].content.clone();
    assert!(
        update_tool_result_block_content(5, &mut blocks, &envelope).is_ok(),
        "case=out_of_bounds"
    );
    assert_eq!(blocks[0].content, "original_1", "case=out_of_bounds");
    assert_eq!(blocks[1].content, after_in_bounds, "case=out_of_bounds");
}
