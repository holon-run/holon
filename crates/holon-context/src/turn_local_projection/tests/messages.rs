use super::*;
use crate::turn_local_projection::tool_summary::build_round_recap_line;

#[test]
fn inference_time_appends_without_rewriting_previous_request_prefix() {
    let first_time = "runtime time: first";
    let second_time = "runtime time: second";
    let third_time = "runtime time: third";
    let TurnLocalProjectionOutcome::Projection(first) =
        project_with_inference_time(&[], 10_000, first_time)
    else {
        panic!("first projection");
    };
    let mut round = fixture_round_with_follow_up(1, "answer", "new input");
    round.inference_time = Some(first_time.into());
    let TurnLocalProjectionOutcome::Projection(second) =
        project_with_inference_time(&[round.clone()], 10_000, second_time)
    else {
        panic!("second projection");
    };
    // Compare the complete first request prefix, including its emitted time.
    for (old, new) in first.conversation.iter().zip(&second.conversation) {
        assert_eq!(format!("{old:?}"), format!("{new:?}"));
    }
    assert!(second
        .conversation
        .last()
        .is_some_and(|message| is_inference_time_message(message, second_time)));
    let mut next =
        fixture_round_with_tool(2, "tool", "ExecCommand", serde_json::json!({"cmd": "true"}));
    next.inference_time = Some(second_time.into());
    let TurnLocalProjectionOutcome::Projection(third) =
        project_with_inference_time(&[round, next], 10_000, third_time)
    else {
        panic!("third projection");
    };
    for (old, new) in second.conversation.iter().zip(&third.conversation) {
        assert_eq!(format!("{old:?}"), format!("{new:?}"));
    }
    assert!(third
        .conversation
        .last()
        .is_some_and(|message| is_inference_time_message(message, third_time)));
}

#[test]
fn inference_time_survives_round_receipt_compaction_and_degradation() {
    let mut round = fixture_round(1, &"answer ".repeat(500));
    let original_time = "  runtime time: original\n";
    round.inference_time = Some(original_time.into());
    for messages in [
        exact_round_messages(&round),
        compacted_round_messages(&round, usize::MAX).unwrap().0,
        degraded_round_messages(&round, 100).0,
    ] {
        let time_index = messages
            .iter()
            .position(|message| is_inference_time_message(message, original_time))
            .expect("historical inference time must survive projection");
        assert!(matches!(
            messages.get(time_index + 1),
            Some(ConversationMessage::AssistantBlocks(_))
        ));
    }
    assert_eq!(
        estimate_round_tokens(&round),
        round.estimated_tokens + estimate_text_tokens(original_time)
    );
}

#[test]
fn turn_local_round_recap_preserves_single_and_batch_command_recovery_identity() {
    for (case, round_num, summary, tool_name, input, expected, forbidden) in [
        (
            "single_command",
            3usize,
            "running a diagnostic command",
            "ExecCommand",
            serde_json::json!({"cmd": "python - <<'PY'\nprint('turn_recap_hidden_1246')\nPY"}),
            &[
                "recoverable_command_inputs=[ExecCommand",
                "tool_call_id=call_3",
                "cmd_digest=",
            ][..],
            &["cmd_preview=", "turn_recap_hidden_1246"][..],
        ),
        (
            "batch_command",
            4usize,
            "running command batch",
            "ExecCommandBatch",
            serde_json::json!({
                "items": [
                    {"cmd": "rg -n \"foo\" src"},
                    {"cmd": "node - <<'NODE'\nconsole.log('turn_batch_hidden_1246')\nNODE"}
                ]
            }),
            &[
                "recoverable_command_inputs=[ExecCommandBatch",
                "tool_call_id=call_4",
                "item=1 cmd_digest=",
                "item=2 cmd_digest=",
            ][..],
            &["cmd_preview=", "turn_batch_hidden_1246"][..],
        ),
    ] {
        let round = fixture_round_with_tool(round_num, summary, tool_name, input);
        let recap = build_round_recap_line(&round);
        for needle in expected {
            assert!(
                recap.contains(needle),
                "case={case}: missing {needle:?} in {recap:?}"
            );
        }
        for needle in forbidden {
            assert!(
                !recap.contains(needle),
                "case={case}: unexpected {needle:?} in {recap:?}"
            );
        }
    }
}

#[test]
fn compacted_round_recap_preserves_view_image_observation_evidence() {
    let mut round = fixture_round_with_tool(
        5,
        "inspect screenshot",
        "ViewImage",
        serde_json::json!({
            "path": "screenshot.png",
            "prompt": "Read the warning banner."
        }),
    );
    round.tool_result_envelopes = vec![ToolResultEnvelope {
        tool_name: "ViewImage".to_string(),
        status: ToolResultStatus::Success,
        summary_text: Some("generated observation".to_string()),
        input_coercion: None,
        result: Some(serde_json::json!({
            "visual_reference": {
                "id": "vis_warning",
                "mime": "image/png"
            },
            "observation": {
                "schema": "visual_observation.v1",
                "prompt": "Read the warning banner.",
                "summary": "A red warning banner is visible.",
                "ocr": [
                    {"text": "DEPLOY BLOCKED"},
                    {"text": "Fix failing checks"}
                ]
            }
        })),
        error: None,
    }];

    let recap = build_compacted_round_recap(&[round], 1_000);

    assert!(recap.contains("ViewImage visual_observation"));
    assert!(recap.contains("schema=visual_observation.v1"));
    assert!(recap.contains("ref=vis_warning"));
    assert!(recap.contains("summary=\"A red warning banner is visible.\""));
    assert!(recap.contains("ocr=[DEPLOY BLOCKED | Fix failing checks]"));
    assert!(!recap.contains("generated observation"));
}

#[test]
fn exact_round_messages_preserves_tool_only_round_before_interjection_text() {
    let round = fixture_tool_only_round_with_result(
        7,
        "[Operator message received while this turn was in progress]\ncontinue",
    );

    let messages = exact_round_messages(&round);

    assert_eq!(messages.len(), 3);
    match &messages[0] {
        ConversationMessage::AssistantBlocks(blocks) => {
            assert!(matches!(blocks.as_slice(), [ModelBlock::ToolUse { .. }]));
        }
        other => panic!("expected assistant tool-use message, got {other:?}"),
    }
    match &messages[1] {
        ConversationMessage::UserToolResults(results) => {
            assert_eq!(results[0].tool_use_id, "call_7");
        }
        other => panic!("expected tool result message, got {other:?}"),
    }
    match &messages[2] {
        ConversationMessage::UserText(text) => {
            assert!(text.contains("Operator message received"));
        }
        other => panic!("expected follow-up user text, got {other:?}"),
    }
}

#[test]
fn round_projections_synthesize_failed_results_for_missing_tool_results() {
    fn find_results<'a>(messages: &'a [ConversationMessage], case: &str) -> &'a [ToolResultBlock] {
        messages
            .iter()
            .find_map(|message| match message {
                ConversationMessage::UserToolResults(results) => Some(results.as_slice()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("case={case}: expected tool results"))
    }

    // 1. Exact round with single missing tool result
    let exact_round = fixture_round_with_tool(
        3,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );
    let exact_msgs = exact_round_messages(&exact_round);
    assert_eq!(exact_msgs.len(), 2, "case=exact_missing");
    let results = find_results(&exact_msgs, "exact_missing");
    assert_eq!(results.len(), 1, "case=exact_missing");
    assert_eq!(results[0].tool_use_id, "call_3", "case=exact_missing");
    assert!(results[0].is_error, "case=exact_missing");
    assert_eq!(
        results[0].content,
        holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL,
        "case=exact_missing"
    );

    // 2. Exact round synthesizes only the missing result when another result exists
    let mut partial_round = fixture_round_with_tool(
        4,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );
    partial_round.assistant_blocks.push(ModelBlock::ToolUse {
        id: "call_extra".to_string(),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({ "cmd": "pwd" }),
        kind: holon_provider::provider::ModelToolCallKind::Function,
        provider_data: None,
    });
    partial_round.tool_results.push(ToolResultBlock {
        tool_use_id: "call_extra".to_string(),
        content: "ok".to_string(),
        is_error: false,
        error: None,
    });
    let partial_msgs = exact_round_messages(&partial_round);
    assert_eq!(partial_msgs.len(), 2, "case=exact_partial");
    let results = find_results(&partial_msgs, "exact_partial");
    assert_eq!(results.len(), 2, "case=exact_partial");
    assert_eq!(results[0].tool_use_id, "call_extra", "case=exact_partial");
    assert!(!results[0].is_error, "case=exact_partial");
    assert_eq!(results[1].tool_use_id, "call_4", "case=exact_partial");
    assert!(results[1].is_error, "case=exact_partial");
    assert_eq!(
        results[1].content,
        holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL,
        "case=exact_partial"
    );

    // 3. Compacted round with missing tool result
    let compacted_round = fixture_round_with_tool(
        5,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );
    let (compacted_msgs, stats) = compacted_round_messages(&compacted_round, 8_000)
        .expect("compaction should succeed for a small round");
    assert_eq!(stats.compacted_tool_results, 0, "case=compacted_missing");
    let results = find_results(&compacted_msgs, "compacted_missing");
    assert_eq!(results.len(), 1, "case=compacted_missing");
    assert_eq!(results[0].tool_use_id, "call_5", "case=compacted_missing");
    assert!(results[0].is_error, "case=compacted_missing");

    // 4. Degraded round with missing tool result
    let degraded_round = fixture_round_with_tool(
        6,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );
    let (degraded_msgs, _trimmed) = degraded_round_messages(&degraded_round, 4_000);
    let results = find_results(&degraded_msgs, "degraded_missing");
    assert_eq!(results.len(), 1, "case=degraded_missing");
    assert_eq!(results[0].tool_use_id, "call_6", "case=degraded_missing");
    assert!(results[0].is_error, "case=degraded_missing");
    assert_eq!(
        results[0].content,
        holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL,
        "case=degraded_missing"
    );
}

#[test]
fn build_turn_local_projection_includes_runtime_reminder() {
    let prompt_frame = fixture_prompt_frame();
    let reminder = build_turn_budget_warning(5, 4);

    let projection = build_turn_local_projection_with_runtime_reminder(
        &prompt_frame,
        &[],
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        4_000,
        4_000,
        120,
        2_500,
        Some(&reminder),
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    assert!(projection.conversation.iter().any(|message| matches!(
        message,
        ConversationMessage::UserText(text) if text == &reminder
    )));
    assert!(projection.compaction.is_none());
}

#[test]
fn compacted_tool_result_projection_uses_canonical_recoverable_receipt() {
    let mut round = fixture_round_with_tool(
        1,
        "inspect command",
        "ExecCommand",
        serde_json::json!({"cmd": "printf ok"}),
    );
    let envelope = ToolResultEnvelope {
        tool_name: "ExecCommand".into(),
        status: ToolResultStatus::Success,
        summary_text: Some("completed exit_status=0 truncated=true".into()),
        input_coercion: None,
        result: Some(serde_json::json!({
            "stdout_preview": "sensitive-large-payload ".repeat(500),
            "output_ref": "tool_execution:tool_123:output",
            "stdout_ref": "tool_execution:tool_123:stdout",
            "truncated": true,
            "artifacts": [{"path": "/tmp/full-output.log"}],
            "task_handle": {"task_id": "task_123", "status": "completed"},
            "details": {"path": "/tmp/not-an-artifact"}
        })),
        error: None,
    };
    round.tool_results = vec![ToolResultBlock {
        tool_use_id: "call_1".into(),
        content: serde_json::to_string(&envelope).unwrap(),
        is_error: false,
        error: None,
    }];
    round.tool_result_envelopes = vec![envelope];
    round.estimated_tokens =
        build_round_estimated_tokens(&round.assistant_blocks, &round.tool_results, &[]);
    let prompt_frame = fixture_prompt_frame();
    let tool_budget = 250;
    let (projected_messages, stats) =
        compacted_round_messages(&round, tool_budget).expect("compact receipt should fit");
    let compacted_conversation = [
        vec![ConversationMessage::UserBlocks(
            prompt_frame.context_blocks.clone(),
        )],
        projected_messages,
    ]
    .concat();
    let compacted_tokens = estimate_projection_tokens(&prompt_frame, &compacted_conversation);
    let exact_tokens = estimate_projection_tokens(
        &prompt_frame,
        &[
            vec![ConversationMessage::UserBlocks(
                prompt_frame.context_blocks.clone(),
            )],
            exact_round_messages(&round),
        ]
        .concat(),
    );

    let projection = build_turn_local_projection_with_runtime_reminder(
        &prompt_frame,
        &[round],
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-tool".into()),
        exact_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 100,
        compacted_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS,
        100,
        tool_budget,
        None,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection.compaction.expect("tool result should compact");
    assert_eq!(stats.compacted_tool_results, 1);
    assert_eq!(compaction.compacted_tool_results, 1);
    assert_eq!(compaction.preserved_artifact_refs, 3);
    let rendered = format!("{:?}", projection.conversation);
    assert!(rendered.contains("completed exit_status=0 truncated=true"));
    assert!(rendered.contains("tool_execution:tool_123:output"));
    assert!(rendered.contains("task_123"));
    assert!(rendered.contains("/tmp/full-output.log"));
    assert!(rendered.contains("sensitive-large-payload"));
    assert!(rendered.contains("end_exclusive"));
}

#[test]
fn compacted_tool_results_share_queue_semantics_with_immediate_delivery() {
    let items = (0..22).map(|index| serde_json::json!({
        "id": format!("work_{index:015x}"), "objective": format!("Task {index} {}", "long ".repeat(200)),
        "state": "open", "scheduling_state": "yielded", "is_current": index == 0,
        "plan_artifact": {"preview": "p".repeat(1600)}
    })).collect::<Vec<_>>();
    let tool = holon_tools::ToolResult::success(
        "ListWorkItems",
        serde_json::json!({
            "filter": "open", "limit": 22, "returned": 22, "total_matching": 22,
            "work_items": items, "output_ref": "tool_execution:queue:output"
        }),
        None,
    );
    let immediate = holon_tools::builtins::render_tool_result_for_model_with_context(
        &tool,
        &holon_tools::builtins::ToolModelRenderContext {
            tool_execution_id: "queue",
            tool_output_budget_estimated_tokens: 2500,
        },
    )
    .unwrap();
    let mut round =
        fixture_round_with_tool(1, "inspect queue", "ListWorkItems", serde_json::json!({}));
    round.tool_results = vec![ToolResultBlock {
        tool_use_id: "call_1".into(),
        content: serde_json::to_string(&tool.envelope).unwrap(),
        is_error: false,
        error: None,
    }];
    round.tool_result_envelopes = vec![tool.envelope];
    let (messages, _) = compacted_round_messages(&round, 2500).unwrap();
    let historical = messages
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserToolResults(results) => results.first(),
            _ => None,
        })
        .unwrap();
    let immediate: serde_json::Value = serde_json::from_str(&immediate).unwrap();
    let historical: serde_json::Value = serde_json::from_str(&historical.content).unwrap();
    assert_eq!(historical["result"], immediate["result"]);
    assert_eq!(
        historical["result"]["work_items"].as_array().unwrap().len(),
        22
    );
    assert_eq!(
        historical["result"]["work_items"][0]["scheduling_state"],
        "yielded"
    );
}

#[test]
fn compacted_tool_result_projection_fails_closed_when_minimum_receipt_cannot_fit() {
    let mut round = fixture_round_with_tool(
        1,
        "inspect command",
        "ExecCommand",
        serde_json::json!({"cmd": "printf ok"}),
    );
    let envelope = ToolResultEnvelope {
        tool_name: "ExecCommand".into(),
        status: ToolResultStatus::Success,
        summary_text: Some("completed".into()),
        input_coercion: None,
        result: Some(serde_json::json!({"output_ref": "tool_execution:tool_123:output"})),
        error: None,
    };
    round.tool_results = vec![ToolResultBlock {
        tool_use_id: "call_1".into(),
        content: format!(
            "{}{}",
            serde_json::to_string(&envelope).unwrap(),
            "x".repeat(2_000)
        ),
        is_error: false,
        error: None,
    }];
    round.tool_result_envelopes = vec![envelope];
    round.estimated_tokens =
        build_round_estimated_tokens(&round.assistant_blocks, &round.tool_results, &[]);
    let prompt_frame = fixture_prompt_frame();
    let exact_tokens = estimate_projection_tokens(
        &prompt_frame,
        &[
            vec![ConversationMessage::UserBlocks(
                prompt_frame.context_blocks.clone(),
            )],
            exact_round_messages(&round),
        ]
        .concat(),
    );

    let projection = build_turn_local_projection_with_runtime_reminder(
        &prompt_frame,
        &[round],
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-tool-fail".into()),
        exact_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 100,
        CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 10,
        100,
        1,
        None,
    );

    let TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) = projection else {
        panic!("minimum compact receipt must fail closed");
    };
    assert_eq!(diagnostics.reason, "minimum_compact_tool_receipt_unfit");
}

#[test]
fn build_turn_local_projection_checkpoint_modes_preserve_projection_boundaries() {
    let rounds = vec![
        fixture_round(1, &"huge ".repeat(300)),
        fixture_round(2, &"compact ".repeat(30)),
        fixture_round(3, &"compact ".repeat(30)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut exact_tail_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    exact_tail_conversation.extend(exact_round_messages(&rounds[1]));
    exact_tail_conversation.extend(exact_round_messages(&rounds[2]));
    let prompt_budget = estimate_projection_tokens(&prompt_frame, &exact_tail_conversation)
        + estimate_text_tokens(COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT)
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
        - 1;

    for (case, state, req_id, expected_mode, expected_prev_round) in [
        (
            "full_checkpoint",
            TurnLocalCheckpointAnchor::default(),
            "req-full",
            TurnLocalCheckpointMode::Full,
            None,
        ),
        (
            "delta_checkpoint",
            checkpoint_state_with_latest("continuation notes", 1, 0),
            "req-delta",
            TurnLocalCheckpointMode::Delta,
            Some(1usize),
        ),
    ] {
        let projection = build_turn_local_projection(
            &prompt_frame,
            &rounds,
            &[],
            &state,
            Some(req_id.into()),
            prompt_budget,
            120,
        );
        let TurnLocalProjectionOutcome::Projection(projection) = projection else {
            panic!("case={case}: expected projection outcome");
        };
        let compaction = projection.compaction.expect("expected compaction stats");
        assert_eq!(
            compaction.checkpoint_mode,
            Some(expected_mode),
            "case={case}"
        );
        assert_eq!(
            compaction.previous_checkpoint_round, expected_prev_round,
            "case={case}"
        );
        assert_eq!(
            compaction.compacted_rounds + compaction.exact_tail_rounds,
            rounds.len(),
            "case={case}"
        );
    }
}

#[test]
fn build_compacted_round_recap_keeps_most_recent_rounds_in_ascending_order_and_omits_oldest() {
    // 1. Round 2 is oversized while Round 3 fits -> retains newest Round 3 and omits oldest 2 (Rounds 1 & 2).
    let partial_rounds = vec![
        fixture_round(1, "short"),
        fixture_round(2, &"very long ".repeat(80)),
        fixture_round(3, "short again"),
    ];
    let round3_line = build_round_recap_line(&partial_rounds[2]);
    let omission_two = "- Older compacted rounds omitted from this recap due to budget: 2";
    let partial_budget = estimate_text_tokens(&format!(
        "Turn-local recap for older completed rounds (runtime-generated deterministic summary):\n{omission_two}\n{round3_line}"
    )) + 4;
    let partial_recap = build_compacted_round_recap(&partial_rounds, partial_budget);
    assert!(
        !partial_recap.contains("Round 1"),
        "case=partial: {partial_recap}"
    );
    assert!(
        !partial_recap.contains("Round 2"),
        "case=partial: {partial_recap}"
    );
    assert!(
        partial_recap.contains("Round 3"),
        "case=partial: {partial_recap}"
    );
    assert!(
        partial_recap.contains(omission_two),
        "case=partial: {partial_recap}"
    );

    // 2. Non-1-based round numbers: oldest round 10 is oversized, rounds 11 & 12 fit ->
    // keeps rounds 11 & 12 in ascending order and omits only the oldest round (10).
    let offset_rounds = vec![
        fixture_round(10, &"very long ".repeat(200)),
        fixture_round(11, "short eleven"),
        fixture_round(12, "short twelve"),
    ];
    let round11_line = build_round_recap_line(&offset_rounds[1]);
    let round12_line = build_round_recap_line(&offset_rounds[2]);
    let omission_one = "- Older compacted rounds omitted from this recap due to budget: 1";
    let offset_budget = estimate_text_tokens(&format!(
        "Turn-local recap for older completed rounds (runtime-generated deterministic summary):\n{omission_one}\n{round11_line}\n{round12_line}"
    )) + 4;
    let offset_recap = build_compacted_round_recap(&offset_rounds, offset_budget);
    assert!(
        !offset_recap.contains("Round 10"),
        "case=offset: {offset_recap}"
    );
    assert!(
        offset_recap.contains(omission_one),
        "case=offset: {offset_recap}"
    );
    let pos_11 = offset_recap
        .find("Round 11")
        .expect("case=offset: expected Round 11");
    let pos_12 = offset_recap
        .find("Round 12")
        .expect("case=offset: expected Round 12");
    assert!(
        pos_11 < pos_12,
        "case=offset: expected ascending order: {offset_recap}"
    );

    // 3. Budget too small for even the newest round -> omits all 3 by slice position.
    let omission_three = "- Older compacted rounds omitted from this recap due to budget: 3";
    let tiny_rounds = vec![
        fixture_round(10, "short"),
        fixture_round(11, "short"),
        fixture_round(12, &"very long ".repeat(200)),
    ];
    let tiny_budget = estimate_text_tokens(&format!(
        "Turn-local recap for older completed rounds (runtime-generated deterministic summary):\n{omission_three}"
    )) + 10;
    let tiny_recap = build_compacted_round_recap(&tiny_rounds, tiny_budget);
    for label in ["Round 10", "Round 11", "Round 12"] {
        assert!(!tiny_recap.contains(label), "case=tiny: {tiny_recap}");
    }
    assert!(
        tiny_recap.contains(omission_three),
        "case=tiny: {tiny_recap}"
    );
}

#[test]
fn build_turn_local_projection_degraded_last_round_fits_when_exact_does_not() {
    // Baseline fits, last exact round is oversized, but a trimmed version should fit.
    let rounds = vec![
        fixture_round(1, "short"),
        fixture_round_with_large_tool_result(
            2,
            &"assistant text ".repeat(200),
            &"tool output content ".repeat(400),
        ),
    ];
    let prompt_frame = fixture_prompt_frame();

    // Compute the baseline tokens the same way the production code does,
    // so we can set prompt_budget to produce an exact degraded_available.
    let estimated_baseline = estimate_prompt_frame_tokens(&prompt_frame)
        + estimate_prompt_blocks_tokens(&prompt_frame.context_blocks);

    // Choose a degraded budget and set prompt_budget so the code computes
    // exactly the same degraded_available:
    //   effective_budget = prompt_budget - CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
    //   degraded_available = effective_budget - estimated_baseline
    //   => prompt_budget = degraded_budget + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + estimated_baseline
    let degraded_budget = 2000;
    let prompt_budget =
        degraded_budget + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + estimated_baseline;

    let (_degraded_messages, trimmed) = degraded_round_messages(&rounds[1], degraded_budget);
    assert!(trimmed, "expected content to be trimmed");

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        prompt_budget,
        120,
    );

    match projection {
        TurnLocalProjectionOutcome::Projection(proj) => {
            let compaction = proj.compaction.expect("expected compaction stats");
            assert!(
                compaction.last_round_degraded,
                "expected last_round_degraded to be true"
            );
            assert_eq!(compaction.exact_tail_rounds, 1);

            // Verify provenance markers are present.
            let has_provenance = proj.conversation.iter().any(|msg| match msg {
                ConversationMessage::UserText(text) => text.contains("last turn content trimmed"),
                _ => false,
            });
            assert!(
                has_provenance,
                "expected provenance marker in degraded projection"
            );

            // Verify trimmed content markers are present.
            let has_trimmed_marker = proj.conversation.iter().any(|msg| match msg {
                ConversationMessage::AssistantBlocks(blocks) => blocks.iter().any(
                    |b| matches!(b, ModelBlock::Text { text } if text.contains("trimmed from")),
                ),
                ConversationMessage::UserToolResults(results) => {
                    results.iter().any(|r| r.content.contains("trimmed from"))
                }
                _ => false,
            });
            assert!(
                has_trimmed_marker,
                "expected trimmed content marker in degraded projection"
            );
        }
        TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) => {
            panic!(
                "expected degraded projection, got BaselineOverBudget: reason={}",
                diagnostics.reason
            );
        }
    }
}

#[test]
fn build_turn_local_projection_strict_fallback_preserves_one_exact_round() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(170)),
        fixture_round(2, &"beta ".repeat(170)),
        fixture_round(3, &"gamma ".repeat(170)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut minimum_viable_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    minimum_viable_conversation.extend(exact_round_messages(&rounds[2]));
    let prompt_budget = estimate_projection_tokens(&prompt_frame, &minimum_viable_conversation)
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        prompt_budget,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection.compaction.expect("expected compaction stats");

    assert!(compaction.strict_fallback_applied);
    assert_eq!(compaction.exact_tail_rounds, 1);
    assert_eq!(compaction.compacted_rounds, 2);
    assert!(
        projection
            .conversation
            .iter()
            .filter(|message| matches!(message, ConversationMessage::AssistantBlocks(_)))
            .count()
            >= 1
    );
}

#[test]
fn build_turn_local_projection_emits_full_and_delta_checkpoint_prompts_on_compaction() {
    let prompt_frame = fixture_prompt_frame();

    let cases = [
        (
            "full_checkpoint_prompt",
            vec![
                fixture_round(1, &"alpha ".repeat(170)),
                fixture_round(2, &"beta ".repeat(170)),
                fixture_round(3, &"gamma ".repeat(170)),
            ],
            TurnLocalCheckpointAnchor::default(),
            "req-1",
            TurnLocalCheckpointMode::Full,
            None,
            None,
            "progress checkpoint request",
            &[
                "current user goal",
                "what remains unknown",
                "next goal-aligned action",
                "Do not assume the task requires code changes",
            ][..],
            &["start editing", "begin implementation"][..],
        ),
        (
            "delta_checkpoint_prompt",
            vec![
                fixture_round(1, &"alpha ".repeat(170)),
                fixture_round(2, &"beta ".repeat(170)),
                fixture_round(
                    3,
                    &format!(
                        "{} 普通回复，不包含 checkpoint 关键词。",
                        "gamma ".repeat(170)
                    ),
                ),
            ],
            checkpoint_state_with_latest("结构化记录：继续处理 #495。", 2, 0),
            "req-delta",
            TurnLocalCheckpointMode::Delta,
            Some(2usize),
            Some(2usize),
            "delta progress checkpoint request",
            &["结构化记录"][..],
            &[][..],
        ),
    ];

    for (
        case,
        rounds,
        checkpoint_state,
        req_id,
        expected_mode,
        expected_base_round,
        expected_prev_round,
        prompt_marker,
        expected_fragments,
        forbidden_fragments,
    ) in cases
    {
        let checkpoint_request =
            build_turn_local_checkpoint_request(&checkpoint_state, Some(req_id.into()));
        let mut checkpointed_minimum_conversation = vec![ConversationMessage::UserBlocks(
            prompt_frame.context_blocks.clone(),
        )];
        checkpointed_minimum_conversation.extend(exact_round_messages(&rounds[2]));
        checkpointed_minimum_conversation
            .push(ConversationMessage::UserText(checkpoint_request.prompt));
        let prompt_budget =
            estimate_projection_tokens(&prompt_frame, &checkpointed_minimum_conversation)
                + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

        let projection = build_turn_local_projection(
            &prompt_frame,
            &rounds,
            &[],
            &checkpoint_state,
            Some(req_id.into()),
            prompt_budget,
            120,
        );

        let TurnLocalProjectionOutcome::Projection(projection) = projection else {
            panic!("case={case}: expected projection outcome");
        };
        let compaction = projection
            .compaction
            .as_ref()
            .unwrap_or_else(|| panic!("case={case}: expected turn-local compaction"));
        assert_eq!(
            compaction.checkpoint_mode,
            Some(expected_mode),
            "case={case}"
        );
        assert_eq!(
            compaction.checkpoint_request_id.as_deref(),
            Some(req_id),
            "case={case}"
        );
        assert_eq!(
            compaction.checkpoint_anchor_generation,
            Some(0),
            "case={case}"
        );
        assert_eq!(
            compaction.checkpoint_base_round, expected_base_round,
            "case={case}"
        );
        assert_eq!(
            compaction.previous_checkpoint_round, expected_prev_round,
            "case={case}"
        );
        assert!(!compaction.anchor_changed_since_checkpoint, "case={case}");

        let checkpoint = projection
            .conversation
            .iter()
            .find_map(|message| match message {
                ConversationMessage::UserText(text) if text.contains(prompt_marker) => Some(text),
                _ => None,
            })
            .unwrap_or_else(|| panic!("case={case}: missing checkpoint prompt ({prompt_marker})"));
        for fragment in expected_fragments {
            assert!(
                checkpoint.contains(fragment),
                "case={case}: missing {fragment:?}"
            );
        }
        for fragment in forbidden_fragments {
            assert!(
                !checkpoint.contains(fragment),
                "case={case}: unexpected {fragment:?}"
            );
        }
    }
}

#[test]
fn build_turn_local_projection_keeps_follow_up_prompt_final_during_compaction() {
    let follow_up = "Output token limit hit. Continue exactly where you left off. Do not restart.";
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(170)),
        fixture_round(2, &"beta ".repeat(170)),
        fixture_round_with_follow_up(3, &"gamma ".repeat(170), follow_up),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut minimum_viable_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    minimum_viable_conversation.extend(exact_round_messages(&rounds[2]));
    let prompt_budget = estimate_projection_tokens(&prompt_frame, &minimum_viable_conversation)
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        prompt_budget,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    assert!(
        projection.compaction.is_some(),
        "expected turn-local compaction"
    );
    assert!(
        projection.conversation.iter().all(|message| match message {
            ConversationMessage::UserText(text) => !text.contains("progress checkpoint request"),
            _ => true,
        }),
        "checkpoint prompt must not override continuation recovery"
    );
    let last_user_text = projection
        .conversation
        .iter()
        .rev()
        .find_map(|message| match message {
            ConversationMessage::UserText(text) => Some(text.as_str()),
            _ => None,
        })
        .expect("missing final user text");
    assert_eq!(last_user_text, follow_up);
}

#[test]
fn degraded_round_messages_skips_trimming_below_floor_or_without_trimmable_content() {
    // 1. Tool-only round without trimmable text/results returns exact + synthesized sentinel
    let call = ToolCall {
        id: "call_1".to_string(),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({"cmd": "echo hi"}),
    };
    let tool_only = TurnRoundRecord {
        inference_time: None,
        round: 1,
        assistant_blocks: vec![ModelBlock::ToolUse {
            id: call.id.clone(),
            name: call.name.clone(),
            input: call.input.clone(),
            kind: holon_provider::provider::ModelToolCallKind::Function,
            provider_data: None,
        }],
        text_blocks: Vec::new(),
        tool_calls: vec![call],
        tool_results: Vec::new(),
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts: Vec::new(),
        runtime_control_texts: Vec::new(),
        estimated_tokens: 10,
    };
    let (messages, trimmed) = degraded_round_messages(&tool_only, 100);
    assert!(!trimmed, "case=no_trimmable");
    assert_eq!(messages.len(), 2, "case=no_trimmable");
    match &messages[1] {
        ConversationMessage::UserToolResults(results) => {
            assert_eq!(results.len(), 1, "case=no_trimmable");
            assert_eq!(results[0].tool_use_id, "call_1", "case=no_trimmable");
            assert!(results[0].is_error, "case=no_trimmable");
            assert_eq!(
                results[0].content,
                holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL,
                "case=no_trimmable"
            );
        }
        other => panic!("case=no_trimmable: expected synthesized tool result, got {other:?}"),
    }

    // 2. Short text within budget is not trimmed and has no provenance marker
    let short_round = fixture_round(1, "hello world");
    let (short_msgs, short_trimmed) = degraded_round_messages(&short_round, 10_000);
    assert!(!short_trimmed, "case=short_text");
    assert!(
        !short_msgs
            .iter()
            .any(|m| matches!(m, ConversationMessage::UserText(t) if t.contains("trimmed"))),
        "case=short_text: should not emit provenance marker"
    );

    // 3. Content below DEGRADED_ROUND_MINIMUM_CONTENT_CHARS is never trimmed even at budget=1
    let floor_round = fixture_round(1, &"x".repeat(150));
    let (_floor_msgs, floor_trimmed) = degraded_round_messages(&floor_round, 1);
    assert!(!floor_trimmed, "case=below_minimum_content_chars_floor");
}

#[test]
fn degraded_round_messages_trims_oversized_text_and_tool_results_preserving_followups() {
    // 1. Large assistant text is trimmed with provenance marker and preserves follow-up text
    let large_text = "word ".repeat(500);
    let follow_up = "user follow-up instruction";
    let text_round = fixture_round_with_follow_up(1, &large_text, follow_up);
    let (messages, trimmed) = degraded_round_messages(&text_round, 100);
    assert!(trimmed, "case=large_text_with_followup");
    match &messages[0] {
        ConversationMessage::UserText(t) => {
            assert!(
                t.contains("trimmed to fit prompt budget"),
                "case=large_text_with_followup: unexpected provenance marker: {t}"
            );
        }
        other => panic!("case=large_text_with_followup: expected provenance marker, got {other:?}"),
    }
    match &messages[1] {
        ConversationMessage::AssistantBlocks(blocks) => {
            assert_eq!(blocks.len(), 1);
            match &blocks[0] {
                ModelBlock::Text { text } => {
                    assert!(text.contains("[runtime: assistant text trimmed from"));
                    assert!(text.chars().count() < large_text.chars().count());
                }
                other => panic!("expected Text block, got {other:?}"),
            }
        }
        other => panic!("expected AssistantBlocks, got {other:?}"),
    }
    match messages.last().unwrap() {
        ConversationMessage::UserText(t) => assert_eq!(t, follow_up),
        other => panic!("expected follow-up UserText, got {other:?}"),
    }

    // 2. Oversized tool results are trimmed with tool output marker
    let tool_round = fixture_round_with_large_tool_result(1, "short", &"output line\n".repeat(300));
    let (messages, trimmed) = degraded_round_messages(&tool_round, 200);
    assert!(trimmed, "case=large_tool_result");
    let results = messages
        .iter()
        .find_map(|m| match m {
            ConversationMessage::UserToolResults(results) => Some(results),
            _ => None,
        })
        .expect("case=large_tool_result: should have tool results");
    assert_eq!(results.len(), 1);
    assert!(results[0]
        .content
        .contains("[runtime: tool output trimmed from"));

    // 3. Non-trimmable ToolUse input tokens are deducted from available budget
    let deducted_round = fixture_round_with_tool(
        1,
        &"content ".repeat(100),
        "BigTool",
        serde_json::json!({ "data": "x".repeat(800) }),
    );
    let (messages, trimmed) = degraded_round_messages(&deducted_round, 300);
    assert!(trimmed, "case=deducts_non_trimmable_tokens");
    let assistant_blocks = messages
        .iter()
        .find_map(|m| match m {
            ConversationMessage::AssistantBlocks(blocks) => Some(blocks),
            _ => None,
        })
        .expect("case=deducts_non_trimmable_tokens: expected assistant blocks");
    assert!(
        assistant_blocks.iter().any(|b| {
            matches!(b, ModelBlock::Text { text } if text.contains("[runtime: assistant text trimmed"))
        }),
        "case=deducts_non_trimmable_tokens: trimmed text should carry trim marker"
    );
}

#[test]
fn append_follow_up_user_texts_updates_tokens_only_when_non_empty() {
    let mut round = fixture_round(1, "text");
    let original_tokens = round.estimated_tokens;
    append_follow_up_user_texts(&mut round, Vec::new());
    assert!(round.follow_up_user_texts.is_empty(), "case=empty");
    assert_eq!(round.estimated_tokens, original_tokens, "case=empty");

    append_follow_up_user_texts(
        &mut round,
        vec!["follow up 1".to_string(), "follow up 2".to_string()],
    );
    assert_eq!(round.follow_up_user_texts.len(), 2, "case=non_empty");
    assert!(
        round.estimated_tokens > original_tokens,
        "case=non_empty: tokens should increase after adding follow-up texts"
    );
}

#[test]
fn fold_repeated_tool_call_rounds_collapses_identical_rounds() {
    // Three rounds with identical tool calls (same name + input, different ids).
    let rounds = vec![
        fixture_round_with_tool(
            1,
            &"checking ".repeat(50),
            "ExecCommand",
            serde_json::json!({"cmd": "gh pr checks"}),
        ),
        fixture_round_with_tool(
            2,
            &"checking ".repeat(50),
            "ExecCommand",
            serde_json::json!({"cmd": "gh pr checks"}),
        ),
        fixture_round_with_tool(
            3,
            &"checking ".repeat(50),
            "ExecCommand",
            serde_json::json!({"cmd": "gh pr checks"}),
        ),
    ];
    let prompt_frame = fixture_prompt_frame();

    // Build the exact conversation to find its token count.
    let mut exact_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    for round in &rounds {
        exact_conversation.extend(exact_round_messages(round));
    }
    let exact_tokens = estimate_projection_tokens(&prompt_frame, &exact_conversation);

    // Set a budget that is exceeded by the exact conversation but not by the folded one.
    // The folded conversation replaces 2 of 3 rounds with a short marker.
    let tight_budget = exact_tokens.saturating_sub(50) + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-fold".into()),
        tight_budget,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome, not baseline over budget");
    };

    // Folding should have triggered compaction.
    let compaction = projection
        .compaction
        .as_ref()
        .expect("compaction stats should be present after folding");
    assert!(
        compaction.compacted_rounds >= 2,
        "expected at least 2 rounds folded, got {}",
        compaction.compacted_rounds
    );

    // The folded conversation should contain the omission marker.
    let has_marker = projection.conversation.iter().any(|msg| {
        matches!(msg, ConversationMessage::UserText(t) if t.contains("repeated identical tool call round(s) omitted"))
    });
    assert!(
        has_marker,
        "folded conversation should contain omission marker"
    );
}

#[test]
fn compacted_prefix_preserves_full_followups_before_paired_tail() {
    let first = format!("first-body-start{}first-body-end", "a".repeat(2400));
    let second = format!("second-body-start{}second-body-end", "b".repeat(1600));
    let rounds = [
        round(&"old-a".repeat(2000), &[&first]),
        round(&"old-b".repeat(2000), &[&second]),
        tool_round("tail-call", &["tail follow-up"]),
    ];
    let frame = prompt_frame();
    let outcome = build_turn_local_projection(
        &frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        None,
        1800,
        1,
    );
    let TurnLocalProjectionOutcome::Projection(projection) = outcome else {
        panic!("full follow-ups and paired tail fit the request budget");
    };
    let stats = projection.compaction.as_ref().unwrap();
    assert_eq!(stats.compacted_rounds, 2);
    assert!(stats.projected_estimated_tokens <= stats.effective_budget_estimated_tokens);
    let first_position = user_text_position(&projection.conversation, &first);
    let second_position = user_text_position(&projection.conversation, &second);
    let tail_position = projection
        .conversation
        .iter()
        .position(|message| matches!(message, ConversationMessage::AssistantBlocks(_)))
        .unwrap();
    assert!(first_position < second_position && second_position < tail_position);
    assert!(matches!(
        &projection.conversation[tail_position + 1],
        ConversationMessage::UserToolResults(results) if results[0].tool_use_id == "tail-call"
    ));
    assert_eq!(
        user_text_position(&projection.conversation, "tail follow-up"),
        tail_position + 2
    );
}

#[test]
fn minimum_projection_fails_instead_of_discarding_prefix_followups() {
    let follow_up = "full pinned evidence".repeat(500);
    let rounds = [round("old", &[&follow_up]), round("tail", &[])];
    let outcome = build_turn_local_projection(
        &prompt_frame(),
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        None,
        1024,
        1,
    );
    let TurnLocalProjectionOutcome::BaselineOverBudget(failure) = outcome else {
        panic!("prefix evidence cannot be dropped or truncated to fit");
    };
    assert!(failure.minimum_projection_estimated_tokens >= estimate_text_tokens(&follow_up));
    assert!(
        failure.minimum_projection_estimated_tokens > failure.effective_budget_estimated_tokens
    );
}

#[test]
fn repeated_tool_round_folding_preserves_omitted_round_followups() {
    let follow_up = "evidence after completed tools".repeat(40);
    let mut first = tool_round("first-call", &[&follow_up]);
    first.assistant_blocks.insert(
        0,
        ModelBlock::Text {
            text: "repeated assistant".repeat(2000),
        },
    );
    first.estimated_tokens = build_round_estimated_tokens(
        &first.assistant_blocks,
        &first.tool_results,
        &first.follow_up_user_texts,
    );
    let rounds = [first, tool_round("last-call", &[])];
    let outcome = build_turn_local_projection(
        &prompt_frame(),
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        None,
        1400,
        1,
    );
    let TurnLocalProjectionOutcome::Projection(projection) = outcome else {
        panic!("folded tools and full evidence fit");
    };
    assert_eq!(projection.compaction.as_ref().unwrap().compacted_rounds, 1);
    assert_eq!(user_text_position(&projection.conversation, &follow_up), 2);
}

#[test]
fn single_round_oversized_tool_output_enforces_tier_zero_budget_without_exact_bypass() {
    let large_stdout = "log line with diagnostic details\n".repeat(450); // ~3,700 tokens (> 2,500)
    let raw_content = serde_json::json!({
        "tool_name": "ExecCommand",
        "status": "success",
        "result": {
            "disposition": "completed",
            "exit_status": 0,
            "truncated": true,
            "output_ref": "tool_execution:exec_round1:output",
            "stdout": large_stdout,
            "artifacts": [
                { "path": "/tmp/exec-round1.log" }
            ]
        }
    })
    .to_string();
    let mut round = fixture_round_with_tool(
        1,
        &"analyzing workspace ".repeat(80),
        "ExecCommand",
        serde_json::json!({ "cmd": "cargo test" }),
    );
    round.tool_results = vec![ToolResultBlock {
        tool_use_id: "call_1".to_string(),
        content: raw_content.clone(),
        is_error: false,
        error: None,
    }];
    round.tool_result_envelopes = vec![ToolResultEnvelope {
        tool_name: "ExecCommand".to_string(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({
            "disposition": "completed",
            "exit_status": 0,
            "truncated": true,
            "output_ref": "tool_execution:exec_round1:output",
            "stdout": large_stdout,
            "artifacts": [
                { "path": "/tmp/exec-round1.log" }
            ]
        })),
        error: None,
    }];
    round.estimated_tokens =
        build_round_estimated_tokens(&round.assistant_blocks, &round.tool_results, &[]);
    assert!(
        estimate_tool_result_block_tokens(&round.tool_results[0]) > 2_500,
        "fixture tool output must exceed 2,500 tokens"
    );

    let prompt_frame = fixture_prompt_frame();
    // Exact conversation fits request_prompt_budget (hard budget), while the
    // tool-bounded conversation exceeds compaction_trigger_budget so projection
    // reaches the single-round fallback branch (rounds.len() < 2).
    let exact_total = estimate_prompt_frame_tokens(&prompt_frame)
        + estimate_prompt_blocks_tokens(&prompt_frame.context_blocks)
        + estimate_round_tokens(&round);
    let request_prompt_budget = exact_total + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 500;
    let compaction_trigger_budget = CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 64;

    let TurnLocalProjectionOutcome::Projection(projection) =
        build_turn_local_projection_with_runtime_reminder(
            &prompt_frame,
            &[round],
            &[],
            &TurnLocalCheckpointAnchor::default(),
            Some("req-single-round-tier0".into()),
            request_prompt_budget,
            compaction_trigger_budget,
            1_000,
            2_500,
            None,
        )
    else {
        panic!("expected single-round tool-bounded projection");
    };

    let compaction = projection
        .compaction
        .expect("single-round Tier-0 fallback must report tool_output_budget_exceeded stats");
    assert_eq!(compaction.trigger_reason, "tool_output_budget_exceeded");
    assert_eq!(compaction.compacted_rounds, 0);
    assert_eq!(compaction.exact_tail_rounds, 1);
    assert_eq!(compaction.compacted_tool_results, 1);
    assert!(compaction.preserved_artifact_refs >= 1);
    assert!(compaction.projected_estimated_tokens < compaction.pre_compaction_estimated_tokens);

    let projected_tool_result = projection
        .conversation
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserToolResults(results) => results.first(),
            _ => None,
        })
        .expect("expected projected tool result");
    assert!(
        estimate_tool_result_block_tokens(projected_tool_result) <= 2_500,
        "projected tool output must stay within 2,500 token Tier-0 budget"
    );
    assert!(projected_tool_result
        .content
        .contains("tool_execution:exec_round1:output"));
}

#[test]
fn build_compacted_round_recap_includes_capped_recovery_hint_and_truncated_output_ref() {
    let long_hint = format!(
        "Retry with bounded line range.\n{}\nCheck exact file offset.",
        "detail ".repeat(40)
    );
    let short_hint = "pass an explicit work_item_id";

    let mut round = fixture_round(4, "inspected failure and truncated output");
    round.tool_result_envelopes = vec![
        ToolResultEnvelope {
            tool_name: "ApplyPatch".to_string(),
            status: ToolResultStatus::Error,
            summary_text: None,
            input_coercion: None,
            result: None,
            error: Some(holon_tools::ToolError {
                kind: "patch_conflict".to_string(),
                message: "hunk context mismatch".to_string(),
                domain: None,
                details: None,
                recovery_hint: Some(long_hint),
                retryable: true,
                source_chain: Vec::new(),
            }),
        },
        ToolResultEnvelope {
            tool_name: "UpdateWorkItem".to_string(),
            status: ToolResultStatus::Error,
            summary_text: None,
            input_coercion: None,
            result: None,
            error: Some(holon_tools::ToolError {
                kind: "invalid_input".to_string(),
                message: "missing id".to_string(),
                domain: None,
                details: None,
                recovery_hint: Some(short_hint.to_string()),
                retryable: false,
                source_chain: Vec::new(),
            }),
        },
        ToolResultEnvelope {
            tool_name: "ExecCommand".to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({
                "disposition": "completed",
                "exit_status": 0,
                "truncated": true,
                "output_ref": "tool_execution:exec_trunc:output"
            })),
            error: None,
        },
        ToolResultEnvelope {
            tool_name: "MemoryGet".to_string(),
            status: ToolResultStatus::Success,
            summary_text: Some("slice loaded".to_string()),
            input_coercion: None,
            result: Some(serde_json::json!({
                "content_truncated": true,
                "output_ref": "tool_execution:mem_trunc:output"
            })),
            error: None,
        },
        ToolResultEnvelope {
            tool_name: "ExecCommand".to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({
                "disposition": "completed",
                "exit_status": 0,
                "truncated": false,
                "output_ref": "tool_execution:exec_full:output"
            })),
            error: None,
        },
    ];

    let recap = build_compacted_round_recap(&[round], 2_000);
    // Long recovery_hint is included, normalized to a single line, and strictly <= 160 chars.
    let marker = "ApplyPatch error patch_conflict: hunk context mismatch recovery_hint=\"";
    let start = recap
        .find(marker)
        .unwrap_or_else(|| panic!("missing capped recovery_hint in recap: {recap}"))
        + marker.len();
    let end = recap[start..]
        .find('"')
        .expect("closing quote for recovery_hint")
        + start;
    let rendered_long_hint = &recap[start..end];
    assert!(
        rendered_long_hint.chars().count() <= 160,
        "recovery_hint exceeded 160 chars ({}): {rendered_long_hint:?}",
        rendered_long_hint.chars().count()
    );
    assert!(!rendered_long_hint.contains('\n'));
    assert!(rendered_long_hint.ends_with('…'));

    // Short recovery_hint appears verbatim.
    assert!(
        recap.contains(&format!("recovery_hint=\"{short_hint}\"")),
        "missing short recovery_hint in recap: {recap}"
    );
    // Truncated tool results include output_ref; non-truncated result does not.
    assert!(
        recap.contains("output_ref=tool_execution:exec_trunc:output"),
        "missing truncated ExecCommand output_ref in recap: {recap}"
    );
    assert!(
        recap.contains("output_ref=tool_execution:mem_trunc:output"),
        "missing truncated MemoryGet output_ref in recap: {recap}"
    );
    assert!(
        !recap.contains("tool_execution:exec_full:output"),
        "non-truncated tool result should not append output_ref in recap: {recap}"
    );
}
