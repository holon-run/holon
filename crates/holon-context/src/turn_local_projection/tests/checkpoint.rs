use super::*;
use holon_tools::ToolError;

#[test]
fn inference_time_is_final_after_checkpoint_compaction() {
    let mut rounds = vec![
        fixture_round(1, &"alpha ".repeat(170)),
        fixture_round(2, &"beta ".repeat(170)),
        fixture_round(3, &"gamma ".repeat(170)),
    ];
    for round in &mut rounds {
        round.inference_time = Some(format!("historical time {}", round.round));
    }
    let time = "current time";
    let frame = fixture_prompt_frame();
    let mut exact = vec![ConversationMessage::UserBlocks(
        frame.context_blocks.clone(),
    )];
    for round in &rounds {
        exact.extend(exact_round_messages(round));
    }
    push_inference_time_message(&mut exact, Some(time));
    let budget =
        estimate_projection_tokens(&frame, &exact) + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS - 1;
    let TurnLocalProjectionOutcome::Projection(projection) =
        project_with_inference_time(&rounds, budget, time)
    else {
        panic!("compacted projection");
    };
    assert!(projection.compaction.is_some());
    assert!(projection
        .conversation
        .last()
        .is_some_and(|message| is_inference_time_message(message, time)));
    assert!(projection
        .conversation
        .iter()
        .any(|message| is_inference_time_message(message, "historical time 3")));
}

#[test]
fn build_turn_local_checkpoint_request_uses_delta_checkpoint_when_anchor_is_unchanged() {
    let state = checkpoint_state_with_latest(
        "进度记录\n当前目标：修复 issue #495。\n下一步：继续检查结构化状态。",
        2,
        3,
    );

    let checkpoint = build_turn_local_checkpoint_request(&state, Some("req-2".into()));

    assert_eq!(checkpoint.mode, TurnLocalCheckpointMode::Delta);
    assert_eq!(checkpoint.request_id.as_deref(), Some("req-2"));
    assert_eq!(checkpoint.previous_checkpoint_round, Some(2));
    assert_eq!(checkpoint.base_round, Some(2));
    assert_eq!(checkpoint.anchor_generation, 3);
    assert!(!checkpoint.anchor_changed_since_checkpoint);
    assert!(checkpoint
        .prompt
        .contains("delta progress checkpoint request"));
    assert!(checkpoint.prompt.contains("Base checkpoint round: 2"));
    assert!(checkpoint.prompt.contains("修复 issue #495"));
    assert!(checkpoint
        .prompt
        .contains("Do not restate the full checkpoint"));
    assert!(checkpoint.prompt.contains("If no material facts changed"));
}

#[test]
fn build_turn_local_checkpoint_request_uses_full_checkpoint_without_latest() {
    let state = TurnLocalCheckpointAnchor::default();

    let checkpoint = build_turn_local_checkpoint_request(&state, Some("req-1".into()));

    assert_eq!(checkpoint.mode, TurnLocalCheckpointMode::Full);
    assert_eq!(checkpoint.request_id.as_deref(), Some("req-1"));
    assert_eq!(checkpoint.previous_checkpoint_round, None);
    assert_eq!(checkpoint.base_round, None);
    assert_eq!(checkpoint.anchor_generation, 0);
    assert!(!checkpoint.anchor_changed_since_checkpoint);
    assert!(
        checkpoint
            .prompt
            .contains("full progress checkpoint request"),
        "expected a new full checkpoint prompt"
    );
}

#[test]
fn build_turn_local_checkpoint_request_uses_full_checkpoint_after_anchor_generation_change() {
    let mut state = checkpoint_state_with_latest("任意旧记录，不需要英文关键词。", 2, 3);
    state.anchor_generation = 4;

    let checkpoint = build_turn_local_checkpoint_request(&state, Some("req-3".into()));

    assert_eq!(checkpoint.mode, TurnLocalCheckpointMode::Full);
    assert_eq!(checkpoint.previous_checkpoint_round, Some(2));
    assert_eq!(checkpoint.base_round, Some(2));
    assert_eq!(checkpoint.anchor_generation, 4);
    assert!(checkpoint.anchor_changed_since_checkpoint);
}

#[test]
fn checkpoint_resume_round_carries_runtime_follow_up_prompt() {
    let round = build_checkpoint_resume_round(
            3,
            "runtime time: checkpoint".into(),
            vec![ModelBlock::Text {
                text: "Progress checkpoint:\n- current user goal: fix issue\n- next goal-aligned action: apply patch".into(),
            }],
            vec![
                "Progress checkpoint:\n- current user goal: fix issue\n- next goal-aligned action: apply patch"
                    .into(),
            ],
        );

    assert_eq!(round.round, 3);
    assert_eq!(
        round.inference_time.as_deref(),
        Some("runtime time: checkpoint")
    );
    assert_eq!(round.tool_calls.len(), 0);
    assert_eq!(round.follow_up_user_texts.len(), 1);
    assert!(round.follow_up_user_texts[0]
        .contains("Continue from the checkpoint's next goal-aligned action now"));
    assert!(round.follow_up_user_texts[0].contains("has not been delivered to the operator"));
    assert!(round.follow_up_user_texts[0].contains("synthesize them"));
    assert!(round.follow_up_user_texts[0].contains("Do not claim"));
    assert!(round.estimated_tokens > 0);
}

#[test]
fn checkpoint_resume_replays_inference_time_before_assistant_response() {
    let checkpoint_time = "runtime time: checkpoint";
    let next_time = "runtime time: continuation";
    let TurnLocalProjectionOutcome::Projection(first) =
        project_with_inference_time(&[], 10_000, checkpoint_time)
    else {
        panic!("checkpoint request projection");
    };
    let round = build_checkpoint_resume_round(
        1,
        checkpoint_time.into(),
        vec![ModelBlock::Text {
            text: "checkpoint response".into(),
        }],
        vec!["checkpoint response".into()],
    );
    assert_eq!(
        estimate_round_tokens(&round),
        round.estimated_tokens + estimate_text_tokens(checkpoint_time)
    );
    let TurnLocalProjectionOutcome::Projection(next) =
        project_with_inference_time(&[round], 10_000, next_time)
    else {
        panic!("checkpoint continuation projection");
    };
    assert!(next.conversation.len() > first.conversation.len());
    for (old, replayed) in first.conversation.iter().zip(&next.conversation) {
        assert_eq!(format!("{old:?}"), format!("{replayed:?}"));
    }
    let checkpoint_time_index = next
        .conversation
        .iter()
        .position(|message| is_inference_time_message(message, checkpoint_time))
        .expect("checkpoint inference time must be replayed");
    assert!(matches!(
        next.conversation.get(checkpoint_time_index + 1),
        Some(ConversationMessage::AssistantBlocks(_))
    ));
    for time in [checkpoint_time, next_time] {
        assert_eq!(
            next.conversation
                .iter()
                .filter(|message| is_inference_time_message(message, time))
                .count(),
            1
        );
    }
    assert!(next
        .conversation
        .last()
        .is_some_and(|message| is_inference_time_message(message, next_time)));
}

#[test]
fn round_invalidates_checkpoint_anchor_for_successful_state_mutation_tools_only() {
    assert!(round_invalidates_checkpoint_anchor(
        &fixture_round_with_tool_result(
            1,
            "patch",
            "ApplyPatch",
            serde_json::json!({ "patch": "--- a/app.txt\n+++ b/app.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n" }),
            ToolResultStatus::Success,
        )
    ));
    assert!(round_invalidates_checkpoint_anchor(
        &fixture_round_with_tool_result(
            2,
            "plan",
            "UpdateWorkItem",
            serde_json::json!({ "work_item_id": "item-1", "plan": [] }),
            ToolResultStatus::Success,
        )
    ));
    assert!(round_invalidates_checkpoint_anchor(
        &fixture_round_with_tool_result(
            3,
            "complete work item",
            "CompleteWorkItem",
            serde_json::json!({ "work_item_id": "item-1" }),
            ToolResultStatus::Success,
        )
    ));
    assert!(!round_invalidates_checkpoint_anchor(
        &fixture_round_with_tool_result(
            4,
            "verify",
            "ExecCommand",
            serde_json::json!({ "cmd": "cargo test --test runtime_compaction" }),
            ToolResultStatus::Success,
        )
    ));
    assert!(!round_invalidates_checkpoint_anchor(
        &fixture_round_with_tool_result(
            5,
            "failed plan",
            "UpdateWorkItem",
            serde_json::json!({ "work_item_id": "item-1", "plan": [] }),
            ToolResultStatus::Error,
        )
    ));
    assert!(!round_invalidates_checkpoint_anchor(
        &fixture_round_with_tool(
            6,
            "call without result",
            "ApplyPatch",
            serde_json::json!({})
        )
    ));
}

#[test]
fn invalidates_checkpoint_for_successful_state_mutation_tools() {
    for tool_name in [
        "CreateWorkItem",
        "PickWorkItem",
        "UpdateWorkItem",
        "CompleteWorkItem",
        "ApplyPatch",
    ] {
        let envelope = ToolResultEnvelope {
            tool_name: tool_name.to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({"ok": true})),
            error: None,
        };
        assert!(
            tool_result_invalidates_checkpoint_anchor(&envelope),
            "{tool_name} success should invalidate checkpoint"
        );
    }
}

#[test]
fn does_not_invalidate_checkpoint_for_failed_state_mutation() {
    let envelope = ToolResultEnvelope {
        tool_name: "CreateWorkItem".to_string(),
        status: ToolResultStatus::Error,
        summary_text: None,
        input_coercion: None,
        result: None,
        error: Some(ToolError {
            kind: "invalid_input".to_string(),
            message: "bad input".to_string(),
            domain: None,
            details: None,
            recovery_hint: None,
            retryable: false,
            source_chain: Vec::new(),
        }),
    };
    assert!(!tool_result_invalidates_checkpoint_anchor(&envelope));
}

#[test]
fn does_not_invalidate_checkpoint_for_non_state_tools() {
    for tool_name in [
        "ExecCommand",
        "WebFetch",
        "ListTasks",
        "WaitFor",
        "CreateAgent",
        "InvokeAgent",
    ] {
        let envelope = ToolResultEnvelope {
            tool_name: tool_name.to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({"ok": true})),
            error: None,
        };
        assert!(
            !tool_result_invalidates_checkpoint_anchor(&envelope),
            "{tool_name} success should NOT invalidate checkpoint"
        );
    }
}
