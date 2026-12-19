use super::*;

fn exec_round_with_envelope(
    round: usize,
    stdout_preview: String,
    output_ref: &str,
    follow_ups: &[&str],
) -> TurnRoundRecord {
    let call = ToolCall {
        id: format!("call_{round}"),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({ "cmd": format!("echo round-{round}") }),
    };
    let result_json = serde_json::json!({
        "outcome": "completed",
        "exit_status": 0,
        "truncated": false,
        "output_ref": output_ref,
        "stdout_preview": stdout_preview,
        "stderr_preview": "",
    });
    let envelope = ToolResultEnvelope {
        tool_name: "ExecCommand".to_string(),
        status: ToolResultStatus::Success,
        summary_text: Some(format!("command round-{round} exited with status 0")),
        input_coercion: None,
        result: Some(result_json.clone()),
        error: None,
    };
    let rendered = serde_json::to_string(&envelope).unwrap();
    let assistant_blocks = vec![
        ModelBlock::Text {
            text: format!("Inspecting round {round}"),
        },
        ModelBlock::ToolUse {
            id: call.id.clone(),
            name: call.name.clone(),
            input: call.input.clone(),
            kind: holon_provider::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
    ];
    let tool_results = vec![ToolResultBlock {
        tool_use_id: call.id.clone(),
        content: rendered,
        is_error: false,
        error: None,
    }];
    let follow_up_user_texts: Vec<String> = follow_ups.iter().map(|s| (*s).to_string()).collect();
    TurnRoundRecord {
        inference_time: None,
        round,
        estimated_tokens: build_round_estimated_tokens(
            &assistant_blocks,
            &tool_results,
            &follow_up_user_texts,
        ),
        assistant_blocks,
        text_blocks: vec![format!("Inspecting round {round}")],
        tool_calls: vec![call],
        tool_results,
        tool_result_envelopes: vec![envelope],
        follow_up_user_texts,
        runtime_control_texts: Vec::new(),
    }
}

#[test]
fn single_round_structured_tool_constraint_produces_valid_json_and_persists_next_round() {
    let huge_payload = "PAYLOAD_R1_SENTINEL_".repeat(1_500);
    let r1 = exec_round_with_envelope(
        1,
        huge_payload.clone(),
        "artifact://r1/stdout",
        &["real user follow-up on round 1"],
    );
    let ladder = recovery_tool_output_budget_ladder(
        std::slice::from_ref(&r1),
        0,
        20_000,
        &TurnLocalCompactionConstraints::default(),
    );
    assert!(
        !ladder.is_empty(),
        "oversized single-round tool result must yield a recovery budget ladder"
    );

    let mut constraints = TurnLocalCompactionConstraints::default();
    constraints.round_tool_output_budgets.insert(1, ladder[0]);

    let TurnLocalProjectionOutcome::Projection(projected_r1) =
        build_turn_local_projection_with_constraints(
            &fixture_prompt_frame(),
            std::slice::from_ref(&r1),
            &[],
            None,
            None,
            190_000,
            140_000,
            32_000,
            20_000,
            None,
            None,
            &constraints,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected compacted single-round projection");
    };

    let tool_results: Vec<&ToolResultBlock> = projected_r1
        .conversation
        .iter()
        .filter_map(|msg| match msg {
            ConversationMessage::UserToolResults(results) => Some(results.iter()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(tool_results.len(), 1);
    assert_eq!(tool_results[0].tool_use_id, "call_1");
    let parsed: Value = serde_json::from_str(&tool_results[0].content)
        .expect("compacted single-round tool result must remain valid JSON, never truncated");
    assert_eq!(parsed["provider_projection_truncated"], Value::Bool(true));
    assert_eq!(
        parsed["output_ref"],
        Value::String("artifact://r1/stdout".into())
    );
    assert!(
        tool_results[0].content.len() < r1.tool_results[0].content.len(),
        "compacted receipt must be strictly smaller than original tool result"
    );
    assert!(
        projected_r1
            .conversation
            .iter()
            .any(|msg| matches!(msg, ConversationMessage::UserText(text) if text == "real user follow-up on round 1")),
        "real follow-up user text must be preserved"
    );

    // Next tool round adds R2 with normal new content; R1 must stay compacted while R2 stays intact.
    let r2 = exec_round_with_envelope(
        2,
        "FRESH_R2_CONTENT_ALLOWED_TO_GROW".repeat(40),
        "artifact://r2/stdout",
        &[],
    );
    let TurnLocalProjectionOutcome::Projection(projected_r2) =
        build_turn_local_projection_with_constraints(
            &fixture_prompt_frame(),
            &[r1.clone(), r2.clone()],
            &[],
            None,
            None,
            190_000,
            140_000,
            32_000,
            20_000,
            None,
            None,
            &constraints,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected projection for subsequent round");
    };
    let r2_tool_results: Vec<&ToolResultBlock> = projected_r2
        .conversation
        .iter()
        .filter_map(|msg| match msg {
            ConversationMessage::UserToolResults(results) => Some(results.iter()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(r2_tool_results.len(), 2);
    assert!(
        r2_tool_results[0].content.len() < r1.tool_results[0].content.len(),
        "R1 must remain compacted in subsequent round"
    );
    assert!(
        serde_json::from_str::<Value>(&r2_tool_results[0].content).is_ok(),
        "R1 receipt must stay valid JSON"
    );
    assert!(
        r2_tool_results[1]
            .content
            .contains("FRESH_R2_CONTENT_ALLOWED_TO_GROW"),
        "new R2 content must be preserved"
    );
}

#[test]
fn multi_round_folded_boundary_and_tail_cap_never_reexpand_compacted_rounds() {
    let r1 = exec_round_with_envelope(
        1,
        "OLD_ROUND_1_SECRET_".repeat(800),
        "artifact://r1/stdout",
        &["interjection from round 1"],
    );
    let r2 = exec_round_with_envelope(
        2,
        "OLD_ROUND_2_SECRET_".repeat(800),
        "artifact://r2/stdout",
        &[],
    );
    let r3 = exec_round_with_envelope(3, "ROUND_3_BODY_".repeat(400), "artifact://r3/stdout", &[]);
    let r4 = exec_round_with_envelope(
        4,
        "NEW_ROUND_4_BODY_".repeat(40),
        "artifact://r4/stdout",
        &[],
    );

    let constraints = TurnLocalCompactionConstraints {
        min_compacted_rounds: 2,
        max_exact_tail_rounds: Some(1),
        round_tool_output_budgets: BTreeMap::new(),
    };

    let TurnLocalProjectionOutcome::Projection(projected) =
        build_turn_local_projection_with_constraints(
            &fixture_prompt_frame(),
            &[r1, r2, r3, r4],
            &[],
            None,
            None,
            190_000,
            140_000,
            32_000,
            20_000,
            None,
            None,
            &constraints,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected constrained multi-round projection");
    };

    let stats = projected
        .compaction
        .as_ref()
        .expect("constrained projection must report compaction stats");
    assert_eq!(stats.compacted_rounds, 3);
    assert_eq!(stats.exact_tail_rounds, 1);

    let serialized = format!("{:?}", projected.conversation);
    assert!(
        !serialized.contains("OLD_ROUND_1_SECRET_"),
        "folded round 1 payload must not re-appear"
    );
    assert!(
        !serialized.contains("OLD_ROUND_2_SECRET_"),
        "folded round 2 payload must not re-appear"
    );
    assert!(
        !serialized.contains("ROUND_3_BODY_"),
        "round 3 must also fold under max_exact_tail_rounds=1"
    );
    assert!(
        serialized.contains("NEW_ROUND_4_BODY_"),
        "newest round 4 must remain exact in tail"
    );
    assert!(
        serialized.contains("interjection from round 1"),
        "real follow-up from folded round must remain preserved"
    );
}
