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
fn turn_local_round_recap_preserves_command_recovery_identity() {
    let command = "python - <<'PY'\nprint('turn_recap_hidden_1246')\nPY";
    let round = fixture_round_with_tool(
        3,
        "running a diagnostic command",
        "ExecCommand",
        serde_json::json!({"cmd": command}),
    );

    let recap = build_round_recap_line(&round);

    assert!(recap.contains("recoverable_command_inputs=[ExecCommand"));
    assert!(recap.contains("tool_call_id=call_3"));
    assert!(recap.contains("cmd_digest="));
    assert!(!recap.contains("cmd_preview="));
    assert!(!recap.contains("turn_recap_hidden_1246"));
}

#[test]
fn turn_local_round_recap_preserves_batch_command_recovery_identity() {
    let round = fixture_round_with_tool(
        4,
        "running command batch",
        "ExecCommandBatch",
        serde_json::json!({
            "items": [
                {"cmd": "rg -n \"foo\" src"},
                {"cmd": "node - <<'NODE'\nconsole.log('turn_batch_hidden_1246')\nNODE"}
            ]
        }),
    );

    let recap = build_round_recap_line(&round);

    assert!(recap.contains("recoverable_command_inputs=[ExecCommandBatch"));
    assert!(recap.contains("tool_call_id=call_4"));
    assert!(recap.contains("item=1 cmd_digest="));
    assert!(recap.contains("item=2 cmd_digest="));
    assert!(!recap.contains("cmd_preview="));
    assert!(!recap.contains("turn_batch_hidden_1246"));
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
fn exact_round_messages_synthesizes_failed_result_for_incomplete_tool_use() {
    let round = fixture_round_with_tool(
        3,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );

    let messages = exact_round_messages(&round);

    assert_eq!(messages.len(), 2);
    match &messages[1] {
        ConversationMessage::UserToolResults(results) => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].tool_use_id, "call_3");
            assert!(results[0].is_error);
            assert_eq!(
                results[0].content,
                holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL
            );
        }
        other => panic!("expected synthesized tool result message, got {other:?}"),
    }
}

#[test]
fn exact_round_messages_synthesizes_only_missing_tool_results() {
    let mut round = fixture_round_with_tool(
        4,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );
    round.assistant_blocks.push(ModelBlock::ToolUse {
        id: "call_extra".to_string(),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({ "cmd": "pwd" }),
        kind: holon_provider::provider::ModelToolCallKind::Function,
        provider_data: None,
    });
    round.tool_results.push(ToolResultBlock {
        tool_use_id: "call_extra".to_string(),
        content: "ok".to_string(),
        is_error: false,
        error: None,
    });

    let messages = exact_round_messages(&round);

    assert_eq!(messages.len(), 2);
    match &messages[1] {
        ConversationMessage::UserToolResults(results) => {
            assert_eq!(results.len(), 2);
            assert_eq!(results[0].tool_use_id, "call_extra");
            assert!(!results[0].is_error);
            assert_eq!(results[1].tool_use_id, "call_4");
            assert!(results[1].is_error);
            assert_eq!(
                results[1].content,
                holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL
            );
        }
        other => panic!("expected tool result message, got {other:?}"),
    }
}

#[test]
fn compacted_round_messages_synthesizes_failed_result_for_incomplete_tool_use() {
    let round = fixture_round_with_tool(
        5,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );

    let (messages, stats) = compacted_round_messages(&round, 8_000)
        .expect("compaction should succeed for a small round");

    assert_eq!(stats.compacted_tool_results, 0);
    match &messages[1] {
        ConversationMessage::UserToolResults(results) => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].tool_use_id, "call_5");
            assert!(results[0].is_error);
        }
        other => panic!("expected synthesized tool result message, got {other:?}"),
    }
}

#[test]
fn degraded_round_messages_synthesizes_failed_result_for_incomplete_tool_use() {
    let round = fixture_round_with_tool(
        6,
        "checking",
        "ExecCommand",
        serde_json::json!({ "cmd": "ls" }),
    );

    let (messages, _trimmed) = degraded_round_messages(&round, 4_000);

    let results = messages
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserToolResults(results) => Some(results),
            _ => None,
        })
        .expect("degraded projection should carry tool results");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].tool_use_id, "call_6");
    assert!(results[0].is_error);
    assert_eq!(
        results[0].content,
        holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL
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
fn build_turn_local_projection_full_checkpoint_preserves_projection_boundaries() {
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
    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-full".into()),
        prompt_budget,
        120,
    );
    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection.compaction.expect("expected compaction stats");
    assert_eq!(
        compaction.checkpoint_mode,
        Some(TurnLocalCheckpointMode::Full)
    );
    assert_eq!(
        compaction.compacted_rounds + compaction.exact_tail_rounds,
        rounds.len()
    );
}

#[test]
fn build_turn_local_projection_delta_checkpoint_preserves_projection_boundaries() {
    let rounds = vec![
        fixture_round(1, &"huge ".repeat(300)),
        fixture_round(2, &"compact ".repeat(30)),
        fixture_round(3, &"compact ".repeat(30)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let checkpoint_state = checkpoint_state_with_latest("continuation notes", 1, 0);
    let mut exact_tail_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    exact_tail_conversation.extend(exact_round_messages(&rounds[1]));
    exact_tail_conversation.extend(exact_round_messages(&rounds[2]));
    let prompt_budget = estimate_projection_tokens(&prompt_frame, &exact_tail_conversation)
        + estimate_text_tokens(COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT)
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
        - 1;
    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &checkpoint_state,
        Some("req-delta".into()),
        prompt_budget,
        120,
    );
    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection.compaction.expect("expected compaction stats");
    assert_eq!(
        compaction.checkpoint_mode,
        Some(TurnLocalCheckpointMode::Delta)
    );
    assert_eq!(compaction.previous_checkpoint_round, Some(1));
    assert_eq!(
        compaction.compacted_rounds + compaction.exact_tail_rounds,
        rounds.len()
    );
}

#[test]
fn build_compacted_round_recap_stops_at_first_round_that_does_not_fit() {
    let rounds = vec![
        fixture_round(1, "short"),
        fixture_round(2, &"very long ".repeat(80)),
        fixture_round(3, "short again"),
    ];
    let round1_line = build_round_recap_line(&rounds[0]);
    let omission_line = "- Older compacted rounds omitted from this recap due to budget: 2";
    let budget = estimate_text_tokens(
            &format!(
                "Turn-local recap for older completed rounds (runtime-generated deterministic summary):\n{round1_line}\n{omission_line}"
            ),
        ) + 4;

    let recap = build_compacted_round_recap(&rounds, budget);

    assert!(recap.contains("Round 1"), "unexpected recap: {recap}");
    assert!(!recap.contains("Round 2"), "unexpected recap: {recap}");
    assert!(!recap.contains("Round 3"), "unexpected recap: {recap}");
    assert!(
        recap.contains("omitted from this recap due to budget: 2"),
        "unexpected recap: {recap}"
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
fn build_turn_local_projection_adds_checkpoint_prompt_when_compaction_applies() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(170)),
        fixture_round(2, &"beta ".repeat(170)),
        fixture_round(3, &"gamma ".repeat(170)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let checkpoint_state = TurnLocalCheckpointAnchor::default();
    let checkpoint_request =
        build_turn_local_checkpoint_request(&checkpoint_state, Some("req-1".into()));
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
    let compaction = projection.compaction.as_ref().expect("compaction stats");
    assert_eq!(
        compaction.checkpoint_mode,
        Some(TurnLocalCheckpointMode::Full)
    );
    assert_eq!(compaction.checkpoint_request_id.as_deref(), Some("req-1"));
    assert_eq!(compaction.checkpoint_anchor_generation, Some(0));
    assert_eq!(compaction.checkpoint_base_round, None);
    assert_eq!(compaction.previous_checkpoint_round, None);
    let checkpoint = projection
        .conversation
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserText(text) if text.contains("progress checkpoint request") => {
                Some(text)
            }
            _ => None,
        })
        .expect("missing progress checkpoint prompt");
    assert!(checkpoint.contains("current user goal"));
    assert!(checkpoint.contains("what remains unknown"));
    assert!(checkpoint.contains("next goal-aligned action"));
    assert!(checkpoint.contains("Do not assume the task requires code changes"));
    assert!(!checkpoint.contains("start editing"));
    assert!(!checkpoint.contains("begin implementation"));
}

#[test]
fn build_turn_local_projection_uses_structured_checkpoint_state_for_delta_prompt() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(170)),
        fixture_round(2, &"beta ".repeat(170)),
        fixture_round(
            3,
            &format!(
                "{} 普通回复，不包含 checkpoint 关键词。",
                "gamma ".repeat(170)
            ),
        ),
    ];
    let checkpoint_state = checkpoint_state_with_latest("结构化记录：继续处理 #495。", 2, 0);
    let prompt_frame = fixture_prompt_frame();
    let checkpoint_request =
        build_turn_local_checkpoint_request(&checkpoint_state, Some("req-delta".into()));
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
        Some("req-delta".into()),
        prompt_budget,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection.compaction.as_ref().expect("compaction stats");
    assert_eq!(
        compaction.checkpoint_mode,
        Some(TurnLocalCheckpointMode::Delta)
    );
    assert_eq!(
        compaction.checkpoint_request_id.as_deref(),
        Some("req-delta")
    );
    assert_eq!(compaction.checkpoint_base_round, Some(2));
    assert_eq!(compaction.previous_checkpoint_round, Some(2));
    assert!(!compaction.anchor_changed_since_checkpoint);
    let checkpoint = projection
        .conversation
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserText(text)
                if text.contains("delta progress checkpoint request") =>
            {
                Some(text)
            }
            _ => None,
        })
        .expect("missing delta checkpoint prompt");
    assert!(checkpoint.contains("结构化记录"));
}

#[test]
fn build_turn_local_projection_omits_checkpoint_prompt_without_compaction() {
    let rounds = vec![fixture_round(1, "short")];

    let projection = build_turn_local_projection(
        &fixture_prompt_frame(),
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        4_096,
        2_048,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    assert!(projection.compaction.is_none());
    assert!(
        projection.conversation.iter().all(|message| match message {
            ConversationMessage::UserText(text) => !text.contains("progress checkpoint request"),
            _ => true,
        }),
        "checkpoint prompt should only appear at a compaction boundary"
    );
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
fn build_compacted_round_recap_uses_round_position_for_omitted_count() {
    let rounds = vec![
        fixture_round(10, &"very long ".repeat(200)),
        fixture_round(11, "short"),
        fixture_round(12, "short"),
    ];
    let omission_line = "- Older compacted rounds omitted from this recap due to budget: 3";
    let budget = estimate_text_tokens(
            &format!(
                "Turn-local recap for older completed rounds (runtime-generated deterministic summary):\n{omission_line}"
            ),
        ) + 10;

    let recap = build_compacted_round_recap(&rounds, budget);

    assert!(!recap.contains("Round 10"), "unexpected recap: {recap}");
    assert!(!recap.contains("Round 11"), "unexpected recap: {recap}");
    assert!(!recap.contains("Round 12"), "unexpected recap: {recap}");
    assert!(recap.contains(omission_line), "unexpected recap: {recap}");
}

#[test]
fn degraded_round_messages_no_trimmable_returns_exact() {
    let call = ToolCall {
        id: "call_1".to_string(),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({"cmd": "echo hi"}),
    };
    let round = TurnRoundRecord {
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
        estimated_tokens: 10,
    };

    let (messages, trimmed) = degraded_round_messages(&round, 100);
    assert!(!trimmed, "should not be trimmed when no trimmable content");
    assert_eq!(
        messages.len(),
        2,
        "assistant blocks plus synthesized failed tool result"
    );
    match &messages[1] {
        ConversationMessage::UserToolResults(results) => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].tool_use_id, "call_1");
            assert!(results[0].is_error);
            assert_eq!(
                results[0].content,
                holon_provider::provider::INCOMPLETE_TOOL_RESULT_SENTINEL
            );
        }
        other => panic!("expected synthesized tool result message, got {other:?}"),
    }
}

#[test]
fn degraded_round_messages_short_text_not_trimmed() {
    let short_text = "hello world";
    let round = fixture_round(1, short_text);

    let (messages, trimmed) = degraded_round_messages(&round, 10_000);
    assert!(!trimmed);
    let has_marker = messages
        .iter()
        .any(|m| matches!(m, ConversationMessage::UserText(t) if t.contains("trimmed")));
    assert!(
        !has_marker,
        "should not have provenance marker for short text"
    );
}

#[test]
fn degraded_round_messages_large_text_is_trimmed_with_marker() {
    let large_text = "word ".repeat(500);
    let round = fixture_round(1, &large_text);

    let (messages, trimmed) = degraded_round_messages(&round, 100);
    assert!(trimmed, "large text should be trimmed");
    match &messages[0] {
        ConversationMessage::UserText(t) => {
            assert!(
                t.contains("trimmed to fit prompt budget"),
                "first message should be provenance marker, got: {t}"
            );
        }
        other => panic!("expected UserText provenance marker, got: {:?}", other),
    }
    match &messages[1] {
        ConversationMessage::AssistantBlocks(blocks) => {
            assert_eq!(blocks.len(), 1);
            match &blocks[0] {
                ModelBlock::Text { text } => {
                    assert!(text.contains("[runtime: assistant text trimmed from"));
                    assert!(text.chars().count() < large_text.chars().count());
                }
                other => panic!("expected Text block, got: {:?}", other),
            }
        }
        other => panic!("expected AssistantBlocks, got: {:?}", other),
    }
}

#[test]
fn degraded_round_messages_tool_results_trimmed() {
    let content = "output line\n".repeat(300);
    let round = fixture_round_with_large_tool_result(1, "short", &content);

    let (messages, trimmed) = degraded_round_messages(&round, 200);
    assert!(trimmed);

    let results_msg = messages
        .iter()
        .find(|m| matches!(m, ConversationMessage::UserToolResults(_)));
    assert!(results_msg.is_some(), "should have tool results message");
    if let Some(ConversationMessage::UserToolResults(results)) = results_msg {
        assert_eq!(results.len(), 1);
        assert!(results[0]
            .content
            .contains("[runtime: tool output trimmed from"));
    }
}

#[test]
fn degraded_round_messages_respects_minimum_content_chars_floor() {
    let text = "x".repeat(150);
    let round = fixture_round(1, &text);

    let (_messages, trimmed) = degraded_round_messages(&round, 1);
    assert!(
        !trimmed,
        "text shorter than DEGRADED_ROUND_MINIMUM_CONTENT_CHARS should not be trimmed"
    );
}

#[test]
fn degraded_round_messages_preserves_follow_up_texts() {
    let large_text = "content ".repeat(500);
    let follow_up = "user follow-up instruction";
    let round = fixture_round_with_follow_up(1, &large_text, follow_up);

    let (messages, trimmed) = degraded_round_messages(&round, 100);
    assert!(trimmed);

    let last_msg = messages.last().unwrap();
    match last_msg {
        ConversationMessage::UserText(t) => assert_eq!(t, follow_up),
        other => panic!("expected follow-up UserText, got: {:?}", other),
    }
}

#[test]
fn degraded_round_messages_deducts_non_trimmable_tokens() {
    // Large ToolUse input (~200 tokens) is non-trimmable. Without deducting
    // it from the budget, the 800-char text would fit within 300*4=1200 chars
    // per item and NOT be trimmed. With the deduction, only ~93 tokens remain
    // for the text (~372 chars), so the text IS trimmed.
    let large_input = serde_json::json!({
        "data": "x".repeat(800),
    });
    let large_text = "content ".repeat(100); // 800 chars
    let round = fixture_round_with_tool(1, &large_text, "BigTool", large_input);

    let (messages, trimmed) = degraded_round_messages(&round, 300);
    assert!(
        trimmed,
        "text should be trimmed because non-trimmable ToolUse tokens reduce the available budget"
    );

    let assistant_msg = messages
        .iter()
        .find(|m| matches!(m, ConversationMessage::AssistantBlocks(_)));
    assert!(assistant_msg.is_some());
    if let Some(ConversationMessage::AssistantBlocks(blocks)) = assistant_msg {
        let has_trim_marker = blocks.iter().any(|b| {
            matches!(b, ModelBlock::Text { text } if text.contains("[runtime: assistant text trimmed"))
        });
        assert!(
            has_trim_marker,
            "trimmed text should contain the runtime trim marker"
        );
    }
}

#[test]
fn round_invalidates_when_any_envelope_invalidates() {
    let mut round = fixture_round(1, "text");
    round.tool_result_envelopes = vec![
        ToolResultEnvelope {
            tool_name: "ExecCommand".to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({})),
            error: None,
        },
        ToolResultEnvelope {
            tool_name: "ApplyPatch".to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({})),
            error: None,
        },
    ];
    assert!(round_invalidates_checkpoint_anchor(&round));
}

#[test]
fn round_does_not_invalidate_when_no_state_mutations() {
    let mut round = fixture_round(1, "text");
    round.tool_result_envelopes = vec![
        ToolResultEnvelope {
            tool_name: "ExecCommand".to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({})),
            error: None,
        },
        ToolResultEnvelope {
            tool_name: "WebFetch".to_string(),
            status: ToolResultStatus::Success,
            summary_text: None,
            input_coercion: None,
            result: Some(serde_json::json!({})),
            error: None,
        },
    ];
    assert!(!round_invalidates_checkpoint_anchor(&round));
}

#[test]
fn round_does_not_invalidate_when_empty_envelopes() {
    let round = fixture_round(1, "text");
    assert!(!round_invalidates_checkpoint_anchor(&round));
}

#[test]
fn append_follow_up_user_texts_empty_is_noop() {
    let mut round = fixture_round(1, "text");
    let original_tokens = round.estimated_tokens;
    append_follow_up_user_texts(&mut round, Vec::new());
    assert!(round.follow_up_user_texts.is_empty());
    assert_eq!(round.estimated_tokens, original_tokens);
}

#[test]
fn append_follow_up_user_texts_extends_and_recalculates_tokens() {
    let mut round = fixture_round(1, "text");
    let original_tokens = round.estimated_tokens;
    append_follow_up_user_texts(
        &mut round,
        vec!["follow up 1".to_string(), "follow up 2".to_string()],
    );
    assert_eq!(round.follow_up_user_texts.len(), 2);
    assert!(
        round.estimated_tokens > original_tokens,
        "tokens should increase after adding follow-up texts"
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
