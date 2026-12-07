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
fn context_management_eligibility_keeps_recent_and_excludes_risky_results() {
    let tool_names = [
        "ExecCommand",
        "ApplyPatch",
        "ExecCommand",
        "SearchText",
        "ReadFile",
        "ExecCommand",
    ];
    let conversation = vec![
        ConversationMessage::AssistantBlocks(
            tool_names
                .iter()
                .enumerate()
                .map(|(index, name)| ModelBlock::ToolUse {
                    id: format!("call_{index}"),
                    name: (*name).to_string(),
                    input: serde_json::json!({}),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                })
                .collect(),
        ),
        ConversationMessage::UserToolResults(
            tool_names
                .iter()
                .enumerate()
                .map(|(index, _)| ToolResultBlock {
                    tool_use_id: format!("call_{index}"),
                    content: format!("result-{index}"),
                    is_error: index == 2,
                    error: None,
                })
                .collect(),
        ),
    ];

    let stats = estimate_context_management_eligible_tool_results(&conversation, 3);

    assert_eq!(stats.eligible_tool_result_count, 1);
    assert_eq!(stats.eligible_tool_result_bytes, "result-0".len());
    assert_eq!(stats.excluded_tool_result_count, 2);
    assert_eq!(stats.retained_recent_tool_result_count, 3);
}

#[test]
fn checkpoint_state_can_resume_from_structured_terminal_checkpoint() {
    let terminal = TurnTerminalRecord {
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

    let state = checkpoint_state_from_last_terminal(Some(&terminal));

    assert!(!state.operator_delivery_pending());
    let latest = state.latest.expect("checkpoint should seed latest state");
    assert_eq!(latest.request_id, "checkpoint-7");
    assert_eq!(latest.requested_at_round, 3);
    assert_eq!(latest.response_round, None);
    assert_eq!(latest.source_turn_index, Some(7));
    assert_eq!(latest.anchor_generation, 2);
    assert_eq!(state.anchor_generation, 5);
    assert!(latest.text.contains("结构化 checkpoint"));
}

#[test]
fn checkpoint_operator_delivery_pending_is_turn_local() {
    let mut state = TurnLocalCheckpointState::default();

    assert!(!state.operator_delivery_pending());
    state.mark_operator_delivery_pending();
    assert!(state.operator_delivery_pending());
    state.clear_operator_delivery_pending();
    assert!(!state.operator_delivery_pending());
}

#[test]
fn checkpoint_state_ignores_terminal_text_without_structured_checkpoint() {
    let terminal = TurnTerminalRecord {
            turn_id: "test-turn".into(),
            turn_index: 7,
            kind: TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: Some(
                "Progress checkpoint:\n\n- current user goal: fix issue\n- next goal-aligned action: apply patch"
                    .into(),
            ),
            no_brief_reason: None,
            checkpoint: None,
            completed_at: chrono::Utc::now(),
            duration_ms: 10,
        };

    let state = checkpoint_state_from_last_terminal(Some(&terminal));

    assert!(state.latest.is_none());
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
fn terminal_checkpoint_from_state_preserves_anchor_generations() {
    let mut state = checkpoint_state_with_latest("结构化 checkpoint", 4, 2);
    state.anchor_generation = 5;

    let checkpoint = terminal_checkpoint_from_state(&state, 9).expect("terminal checkpoint");

    assert_eq!(checkpoint.request_id, "req-4");
    assert_eq!(checkpoint.response_round, Some(4));
    assert_eq!(checkpoint.source_turn_index, Some(9));
    assert_eq!(checkpoint.text, "结构化 checkpoint");
    assert_eq!(checkpoint.checkpoint_anchor_generation, 2);
    assert_eq!(checkpoint.current_anchor_generation, 5);
}

#[test]
fn terminal_checkpoint_from_state_preserves_existing_source_turn() {
    let mut state = checkpoint_state_with_latest("结构化 checkpoint", 4, 2);
    let latest = state.latest.as_mut().expect("latest checkpoint");
    latest.source_turn_index = Some(7);

    let checkpoint = terminal_checkpoint_from_state(&state, 9).expect("terminal checkpoint");

    assert_eq!(checkpoint.source_turn_index, Some(7));
}

#[test]
fn completion_report_texts_captures_text_before_complete_work_item() {
    let blocks = vec![
        ModelBlock::Text {
            text: "This is the completion report.".to_string(),
        },
        ModelBlock::ToolUse {
            id: "call_cw1".to_string(),
            name: "CompleteWorkItem".to_string(),
            input: serde_json::json!({"work_item_id": "work_123"}),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
    ];

    let reports = completion_report_texts_by_tool_id(&blocks);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, "call_cw1");
    assert_eq!(reports[0].1, "This is the completion report.");
}

#[test]
fn completion_report_texts_skips_thinking_blocks() {
    let blocks = vec![
        ModelBlock::Text {
            text: "Report text.".to_string(),
        },
        ModelBlock::Thinking {
            text: "internal reasoning".to_string(),
            signature: "sig1".to_string(),
        },
        ModelBlock::ToolUse {
            id: "call_cw2".to_string(),
            name: "CompleteWorkItem".to_string(),
            input: serde_json::json!({"work_item_id": "work_456"}),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
    ];

    let reports = completion_report_texts_by_tool_id(&blocks);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, "call_cw2");
    assert_eq!(reports[0].1, "Report text.");
}

#[test]
fn completion_report_texts_captures_and_deduplicates_citations() {
    let blocks = vec![
        ModelBlock::Text {
            text: "Report text.".to_string(),
        },
        ModelBlock::Citations {
            citations: vec![
                crate::types::Citation {
                    url: "https://example.com/one".to_string(),
                    title: Some("One".to_string()),
                },
                crate::types::Citation {
                    url: "https://example.com/one".to_string(),
                    title: Some("Duplicate".to_string()),
                },
            ],
        },
        ModelBlock::ToolUse {
            id: "call_citations".to_string(),
            name: "CompleteWorkItem".to_string(),
            input: serde_json::json!({"work_item_id": "work_456"}),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
    ];

    let reports = completion_report_texts_by_tool_id(&blocks);
    assert_eq!(
        reports[0].2,
        vec![crate::types::Citation {
            url: "https://example.com/one".to_string(),
            title: Some("One".to_string()),
        }]
    );
}

#[test]
fn completion_report_texts_clears_pending_on_non_complete_tool() {
    let blocks = vec![
        ModelBlock::Text {
            text: "Some analysis text.".to_string(),
        },
        ModelBlock::ToolUse {
            id: "call_exec".to_string(),
            name: "ExecCommand".to_string(),
            input: serde_json::json!({"cmd": "echo hi"}),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
        ModelBlock::Text {
            text: "Completion report.".to_string(),
        },
        ModelBlock::ToolUse {
            id: "call_cw3".to_string(),
            name: "CompleteWorkItem".to_string(),
            input: serde_json::json!({"work_item_id": "work_789"}),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
    ];

    let reports = completion_report_texts_by_tool_id(&blocks);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, "call_cw3");
    assert_eq!(reports[0].1, "Completion report.");
}

#[test]
fn completion_report_texts_multiple_complete_work_items() {
    let blocks = vec![
        ModelBlock::Text {
            text: "First report.".to_string(),
        },
        ModelBlock::ToolUse {
            id: "call_cw_a".to_string(),
            name: "CompleteWorkItem".to_string(),
            input: serde_json::json!({"work_item_id": "work_a"}),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
        ModelBlock::Text {
            text: "Second report.".to_string(),
        },
        ModelBlock::ToolUse {
            id: "call_cw_b".to_string(),
            name: "CompleteWorkItem".to_string(),
            input: serde_json::json!({"work_item_id": "work_b"}),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
    ];

    let reports = completion_report_texts_by_tool_id(&blocks);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].0, "call_cw_a");
    assert_eq!(reports[0].1, "First report.");
    assert_eq!(reports[1].0, "call_cw_b");
    assert_eq!(reports[1].1, "Second report.");
}

#[test]
fn completion_report_texts_empty_when_no_text_precedes() {
    let blocks = vec![ModelBlock::ToolUse {
        id: "call_cw_empty".to_string(),
        name: "CompleteWorkItem".to_string(),
        input: serde_json::json!({"work_item_id": "work_x"}),
        kind: crate::provider::ModelToolCallKind::Function,
        provider_data: None,
    }];

    let reports = completion_report_texts_by_tool_id(&blocks);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, "call_cw_empty");
    assert_eq!(reports[0].1, "");
}

// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// tool_result_invalidates_checkpoint_anchor tests
// -----------------------------------------------------------------------

#[test]
fn result_work_item_id_extracts_from_nested_result() {
    let envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({
            "work_item": {
                "id": "work_abc123"
            }
        })),
        error: None,
    };
    assert_eq!(
        result_work_item_id(&envelope),
        Some("work_abc123".to_string())
    );
}

#[test]
fn result_work_item_id_none_when_missing_result() {
    let envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: None,
        error: None,
    };
    assert_eq!(result_work_item_id(&envelope), None);
}

#[test]
fn result_work_item_id_none_when_missing_nested_path() {
    let envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({"other": "data"})),
        error: None,
    };
    assert_eq!(result_work_item_id(&envelope), None);
}

// -----------------------------------------------------------------------
// envelope_completes_work_item tests
// -----------------------------------------------------------------------

#[test]
fn envelope_completes_work_item_true_for_valid_completion() {
    let envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({
            "completed_transition": true,
            "work_item": {"id": "work_1"}
        })),
        error: None,
    };
    assert!(envelope_completes_work_item(&envelope));
}

#[test]
fn envelope_completes_work_item_false_for_failed() {
    let envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Error,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({"completed_transition": true})),
        error: None,
    };
    assert!(!envelope_completes_work_item(&envelope));
}

#[test]
fn envelope_completes_work_item_false_for_wrong_tool() {
    let envelope = ToolResultEnvelope {
        tool_name: "UpdateWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({"completed_transition": true})),
        error: None,
    };
    assert!(!envelope_completes_work_item(&envelope));
}

#[test]
fn envelope_completes_work_item_false_for_missing_transition() {
    let envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({"work_item": {"id": "work_1"}})),
        error: None,
    };
    assert!(!envelope_completes_work_item(&envelope));
}

// -----------------------------------------------------------------------
// provider_lineage_failure_text tests
// -----------------------------------------------------------------------

#[test]
fn provider_lineage_failure_text_empty_becomes_default() {
    assert_eq!(provider_lineage_failure_text(""), "provider failed");
    assert_eq!(provider_lineage_failure_text("   "), "provider failed");
}

#[test]
fn provider_lineage_failure_text_non_empty_is_truncated() {
    let short = "connection timeout";
    assert_eq!(provider_lineage_failure_text(short), short);

    let long = "a".repeat(5000);
    let result = provider_lineage_failure_text(&long);
    assert!(
        result.ends_with("..."),
        "long text should be truncated with ellipsis"
    );
    assert!(result.len() < long.len());
}

// -----------------------------------------------------------------------
// provider_lineage_operator_message tests
// -----------------------------------------------------------------------

#[test]
fn operator_message_side_effect_crossed() {
    let msg = provider_lineage_operator_message("anthropic/claude-sonnet", true, "rate limited");
    assert!(msg.starts_with("Queued recovery turn"));
    assert!(msg.contains("current turn stopped after the active provider lineage failed"));
    assert!(msg.contains("Queued recovery turn"));
    assert!(msg.contains("anthropic/claude-sonnet"));
    assert!(msg.contains("rate limited"));
}

#[test]
fn operator_message_no_side_effect() {
    let msg = provider_lineage_operator_message("openai/gpt-4", false, "context too long");
    assert!(msg.starts_with("Queued fallback turn"));
    assert!(msg.contains("current turn stopped before provider output was accepted"));
    assert!(msg.contains("Queued fallback turn"));
    assert!(msg.contains("openai/gpt-4"));
    assert!(msg.contains("context too long"));
}

// -----------------------------------------------------------------------
// estimate_text_tokens tests
// -----------------------------------------------------------------------

#[test]
fn completion_report_warning_produces_correct_json() {
    let warning = completion_report_warning("missing_completion_report", "no report found");
    assert_eq!(
        warning.get("kind").and_then(Value::as_str),
        Some("missing_completion_report")
    );
    assert_eq!(
        warning.get("message").and_then(Value::as_str),
        Some("no report found")
    );
}

// -----------------------------------------------------------------------
// append_completion_warning tests
// -----------------------------------------------------------------------

#[test]
fn append_completion_warning_creates_array_when_missing() {
    let mut envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    };
    let warning = completion_report_warning("test_kind", "test message");
    append_completion_warning(&mut envelope, warning);

    let warnings = envelope
        .result
        .as_ref()
        .unwrap()
        .get("warnings")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].get("kind").and_then(Value::as_str),
        Some("test_kind")
    );
}

#[test]
fn append_completion_warning_appends_to_existing_array() {
    let mut envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({
            "ok": true,
            "warnings": [serde_json::json!({"kind": "existing", "message": "old"})]
        })),
        error: None,
    };
    let warning = completion_report_warning("new_kind", "new message");
    append_completion_warning(&mut envelope, warning);

    let warnings = envelope
        .result
        .as_ref()
        .unwrap()
        .get("warnings")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(warnings.len(), 2);
}

#[test]
fn append_completion_warning_noop_when_no_result() {
    let mut envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: None,
        error: None,
    };
    let warning = completion_report_warning("test", "test");
    append_completion_warning(&mut envelope, warning);
    assert!(envelope.result.is_none());
}

// -----------------------------------------------------------------------
// update_tool_result_block_content tests
// -----------------------------------------------------------------------

#[test]
fn update_tool_result_block_content_updates_correct_index() {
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
    let envelope = ToolResultEnvelope {
        tool_name: "CompleteWorkItem".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({"completion_report_promoted": true})),
        error: None,
    };

    let result = update_tool_result_block_content(1, &mut blocks, &envelope);
    assert!(result.is_ok());
    assert_eq!(
        blocks[0].content, "original_1",
        "index 0 should be unchanged"
    );
    assert!(
        blocks[1].content.contains("completion_report_promoted"),
        "index 1 should be updated"
    );
}

#[test]
fn update_tool_result_block_content_out_of_bounds_is_noop() {
    let mut blocks = vec![ToolResultBlock {
        tool_use_id: "call_1".to_string(),
        content: "original".to_string(),
        is_error: false,
        error: None,
    }];
    let envelope = ToolResultEnvelope {
        tool_name: "Test".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({})),
        error: None,
    };

    let result = update_tool_result_block_content(5, &mut blocks, &envelope);
    assert!(result.is_ok());
    assert_eq!(
        blocks[0].content, "original",
        "content should be unchanged for out-of-bounds index"
    );
}
