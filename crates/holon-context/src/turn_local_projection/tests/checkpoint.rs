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
fn build_turn_local_checkpoint_request_selects_full_or_delta_by_anchor_state() {
    let mut changed_anchor = checkpoint_state_with_latest("任意旧记录，不需要英文关键词。", 2, 3);
    changed_anchor.anchor_generation = 4;

    let cases = [
        (
            "no_latest_uses_full",
            TurnLocalCheckpointAnchor::default(),
            "req-1",
            TurnLocalCheckpointMode::Full,
            None,
            None,
            0u64,
            false,
            &["full progress checkpoint request"][..],
        ),
        (
            "unchanged_anchor_uses_delta",
            checkpoint_state_with_latest(
                "进度记录\n当前目标：修复 issue #495。\n下一步：继续检查结构化状态。",
                2,
                3,
            ),
            "req-2",
            TurnLocalCheckpointMode::Delta,
            Some(2usize),
            Some(2usize),
            3u64,
            false,
            &[
                "delta progress checkpoint request",
                "Base checkpoint round: 2",
                "修复 issue #495",
                "Do not restate the full checkpoint",
                "If no material facts changed",
            ][..],
        ),
        (
            "changed_anchor_generation_uses_full",
            changed_anchor,
            "req-3",
            TurnLocalCheckpointMode::Full,
            Some(2usize),
            Some(2usize),
            4u64,
            true,
            &["full progress checkpoint request"][..],
        ),
    ];

    for (
        case,
        state,
        req_id,
        expected_mode,
        expected_prev_round,
        expected_base_round,
        expected_generation,
        expected_changed,
        expected_fragments,
    ) in cases
    {
        let checkpoint = build_turn_local_checkpoint_request(&state, Some(req_id.into()));
        assert_eq!(checkpoint.mode, expected_mode, "case={case}");
        assert_eq!(
            checkpoint.request_id.as_deref(),
            Some(req_id),
            "case={case}"
        );
        assert_eq!(
            checkpoint.previous_checkpoint_round, expected_prev_round,
            "case={case}"
        );
        assert_eq!(checkpoint.base_round, expected_base_round, "case={case}");
        assert_eq!(
            checkpoint.anchor_generation, expected_generation,
            "case={case}"
        );
        assert_eq!(
            checkpoint.anchor_changed_since_checkpoint, expected_changed,
            "case={case}"
        );
        for fragment in expected_fragments {
            assert!(
                checkpoint.prompt.contains(fragment),
                "case={case}: missing {fragment:?}"
            );
        }
    }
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
    assert!(round.follow_up_user_texts.is_empty());
    assert_eq!(round.runtime_control_texts.len(), 1);
    assert!(round.runtime_control_texts[0]
        .contains("Continue from the checkpoint's next goal-aligned action now"));
    assert!(round.runtime_control_texts[0].contains("has not been delivered to the operator"));
    assert!(round.runtime_control_texts[0].contains("synthesize them"));
    assert!(round.runtime_control_texts[0].contains("Do not claim"));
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
    let ok_envelope = |tool_name: &str| ToolResultEnvelope {
        tool_name: tool_name.to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({})),
        error: None,
    };
    let mut mixed_with_mutation = fixture_round(7, "text");
    mixed_with_mutation.tool_result_envelopes =
        vec![ok_envelope("ExecCommand"), ok_envelope("ApplyPatch")];
    let mut mixed_without_mutation = fixture_round(8, "text");
    mixed_without_mutation.tool_result_envelopes =
        vec![ok_envelope("ExecCommand"), ok_envelope("WebFetch")];

    let cases = [
        (
            "apply_patch_ok",
            fixture_round_with_tool_result(
                1,
                "patch",
                "ApplyPatch",
                serde_json::json!({ "patch": "--- a/app.txt\n+++ b/app.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n" }),
                ToolResultStatus::Success,
            ),
            true,
        ),
        (
            "update_work_item_ok",
            fixture_round_with_tool_result(
                2,
                "plan",
                "UpdateWorkItem",
                serde_json::json!({ "work_item_id": "item-1", "plan": [] }),
                ToolResultStatus::Success,
            ),
            true,
        ),
        (
            "complete_work_item_ok",
            fixture_round_with_tool_result(
                3,
                "complete work item",
                "CompleteWorkItem",
                serde_json::json!({ "work_item_id": "item-1" }),
                ToolResultStatus::Success,
            ),
            true,
        ),
        (
            "exec_command_ok",
            fixture_round_with_tool_result(
                4,
                "verify",
                "ExecCommand",
                serde_json::json!({ "cmd": "cargo test --test runtime_compaction" }),
                ToolResultStatus::Success,
            ),
            false,
        ),
        (
            "update_work_item_error",
            fixture_round_with_tool_result(
                5,
                "failed plan",
                "UpdateWorkItem",
                serde_json::json!({ "work_item_id": "item-1", "plan": [] }),
                ToolResultStatus::Error,
            ),
            false,
        ),
        (
            "call_without_result",
            fixture_round_with_tool(
                6,
                "call without result",
                "ApplyPatch",
                serde_json::json!({}),
            ),
            false,
        ),
        ("mixed_with_mutation", mixed_with_mutation, true),
        ("mixed_without_mutation", mixed_without_mutation, false),
        ("empty_envelopes", fixture_round(9, "text"), false),
    ];

    for (case, round, expected) in cases {
        assert_eq!(
            round_invalidates_checkpoint_anchor(&round),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn tool_result_invalidates_checkpoint_anchor_only_for_successful_state_mutations() {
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
            "case=mutation_success:{tool_name}"
        );
    }

    let failed_mutation = ToolResultEnvelope {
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
    assert!(
        !tool_result_invalidates_checkpoint_anchor(&failed_mutation),
        "case=failed_mutation"
    );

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
            "case=non_state_tool:{tool_name}"
        );
    }
}

#[test]
fn multi_round_compaction_drops_runtime_controls_while_preserving_real_follow_ups() {
    let operator_interjection = "[Operator message received while this turn was in progress]\nPlease verify edge case B before finishing.";
    let runtime_max_output_prompt =
        "Output token limit hit. Continue exactly where you left off. Do not restart.";

    let checkpoint_round = build_checkpoint_resume_round(
        1,
        "runtime time: r1".into(),
        vec![ModelBlock::Text {
            text: format!("Progress checkpoint: {}", "notes ".repeat(220)),
        }],
        vec!["Progress checkpoint".into()],
    );
    let mut mixed_round =
        fixture_round_with_follow_up(2, &"investigation ".repeat(220), operator_interjection);
    mixed_round.runtime_control_texts = vec![runtime_max_output_prompt.to_string()];
    mixed_round.estimated_tokens = build_round_estimated_tokens_with_controls(
        &mixed_round.assistant_blocks,
        &mixed_round.tool_results,
        &mixed_round.follow_up_user_texts,
        &mixed_round.runtime_control_texts,
    );
    let tail_round_3 = fixture_round(3, &"exact tail three ".repeat(90));
    let tail_round_4 = fixture_round(4, &"exact tail four ".repeat(90));
    let rounds = vec![checkpoint_round, mixed_round, tail_round_3, tail_round_4];

    let prompt_frame = fixture_prompt_frame();
    let tail_tokens = estimate_round_tokens(&rounds[2]) + estimate_round_tokens(&rounds[3]);
    let budget = estimate_prompt_frame_tokens(&prompt_frame)
        + estimate_prompt_blocks_tokens(&prompt_frame.context_blocks)
        + tail_tokens
        + estimate_text_tokens(operator_interjection)
        + 180
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let TurnLocalProjectionOutcome::Projection(projection) = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-multi".into()),
        budget,
        tail_tokens + 10,
    ) else {
        panic!("expected compacted projection");
    };
    let compaction = projection.compaction.expect("expected compaction stats");
    assert!(
        compaction.compacted_rounds >= 2,
        "expected rounds 1 and 2 to be compacted, got compacted_rounds={}",
        compaction.compacted_rounds
    );

    let all_user_texts: Vec<&str> = projection
        .conversation
        .iter()
        .filter_map(|message| match message {
            ConversationMessage::UserText(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        all_user_texts.contains(&operator_interjection),
        "real operator interjection must be preserved: {all_user_texts:?}"
    );
    assert!(
        !all_user_texts
            .iter()
            .any(|text| text.contains(CHECKPOINT_RESUME_PROMPT)
                || text.contains("Continue from the checkpoint")),
        "CHECKPOINT_RESUME_PROMPT must never leak into preserved_follow_ups: {all_user_texts:?}"
    );
    assert!(
        !all_user_texts
            .iter()
            .any(|text| text.contains(runtime_max_output_prompt)),
        "runtime control prompts must never leak into preserved_follow_ups: {all_user_texts:?}"
    );

    // Also verify strict fallback (minimum_viable_conversation) keeps only real user follow-ups.
    let min_budget = estimate_prompt_frame_tokens(&prompt_frame)
        + estimate_prompt_blocks_tokens(&prompt_frame.context_blocks)
        + estimate_round_tokens(&rounds[3])
        + estimate_text_tokens(operator_interjection)
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;
    let TurnLocalProjectionOutcome::Projection(strict) = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-strict".into()),
        min_budget,
        64,
    ) else {
        panic!("expected strict fallback projection");
    };
    let strict_user_texts: Vec<&str> = strict
        .conversation
        .iter()
        .filter_map(|message| match message {
            ConversationMessage::UserText(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(strict_user_texts.contains(&operator_interjection));
    assert!(
        !strict_user_texts
            .iter()
            .any(|text| text.contains(CHECKPOINT_RESUME_PROMPT)
                || text.contains(runtime_max_output_prompt)),
        "strict fallback must not retain runtime control prompts: {strict_user_texts:?}"
    );

    // When a checkpoint resume round is still in exact_tail, its runtime prompt stays
    // in exact_tail and suppresses a competing new checkpoint request.
    let active_checkpoint_rounds = vec![
        fixture_round(1, &"old work ".repeat(260)),
        fixture_round(2, &"more old work ".repeat(260)),
        build_checkpoint_resume_round(
            3,
            "runtime time: r3".into(),
            vec![ModelBlock::Text {
                text: "Progress checkpoint:\n- next action: verify".into(),
            }],
            vec!["Progress checkpoint:\n- next action: verify".into()],
        ),
    ];
    let active_tail_tokens = estimate_round_tokens(&active_checkpoint_rounds[2]);
    let active_budget = estimate_prompt_frame_tokens(&prompt_frame)
        + estimate_prompt_blocks_tokens(&prompt_frame.context_blocks)
        + active_tail_tokens
        + 250
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;
    let TurnLocalProjectionOutcome::Projection(active) = build_turn_local_projection(
        &prompt_frame,
        &active_checkpoint_rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-active".into()),
        active_budget,
        active_tail_tokens + 20,
    ) else {
        panic!("expected compacted projection with active checkpoint resume in tail");
    };
    let active_compaction = active.compaction.expect("expected compaction");
    assert!(
        active_compaction.checkpoint_request_id.is_none(),
        "must not append a competing checkpoint request when exact_tail ends with runtime control prompt"
    );
    assert!(
        active.conversation.iter().any(|message| matches!(
            message,
            ConversationMessage::UserText(text) if text == CHECKPOINT_RESUME_PROMPT
        )),
        "CHECKPOINT_RESUME_PROMPT must still be projected while its round is in exact_tail"
    );
}
