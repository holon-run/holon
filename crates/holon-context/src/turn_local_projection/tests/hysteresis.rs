use super::*;

fn exec_tool_round(round: usize, assistant_text: &str, payload: &str) -> TurnRoundRecord {
    let call = ToolCall {
        id: format!("call_{round}"),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({ "cmd": format!("echo step-{round}") }),
    };
    let envelope = ToolResultEnvelope {
        tool_name: "ExecCommand".to_string(),
        status: ToolResultStatus::Success,
        summary_text: Some(format!("command step-{round} exited with status 0")),
        input_coercion: None,
        result: Some(serde_json::json!({
            "outcome": "completed",
            "exit_status": 0,
            "truncated": false,
            "stdout_preview": payload,
        })),
        error: None,
    };
    let rendered = serde_json::to_string(&envelope).unwrap();
    let mut assistant_blocks = Vec::new();
    let mut text_blocks = Vec::new();
    if !assistant_text.is_empty() {
        assistant_blocks.push(ModelBlock::Text {
            text: assistant_text.to_string(),
        });
        text_blocks.push(assistant_text.to_string());
    }
    assistant_blocks.push(ModelBlock::ToolUse {
        id: call.id.clone(),
        name: call.name.clone(),
        input: call.input.clone(),
        kind: holon_provider::provider::ModelToolCallKind::Function,
        provider_data: None,
    });
    let tool_results = vec![ToolResultBlock {
        tool_use_id: call.id.clone(),
        content: rendered,
        is_error: false,
        error: None,
    }];
    TurnRoundRecord {
        inference_time: Some(format!("time-r{round}")),
        round,
        estimated_tokens: build_round_estimated_tokens(&assistant_blocks, &tool_results, &[]),
        assistant_blocks,
        text_blocks,
        tool_calls: vec![call],
        tool_results,
        tool_result_envelopes: vec![envelope],
        follow_up_user_texts: Vec::new(),
        runtime_control_texts: Vec::new(),
        output_limit_recovery_continuation: false,
    }
}

fn apply_patch_round(round: usize, assistant_text: &str, paths: &[&str]) -> TurnRoundRecord {
    let call = ToolCall {
        id: format!("patch_{round}"),
        name: "ApplyPatch".to_string(),
        input: serde_json::json!({
            "patch": format!("*** Begin Patch\n*** Update File: {}\n*** End Patch", paths[0])
        }),
    };
    let envelope = ToolResultEnvelope {
        tool_name: "ApplyPatch".to_string(),
        status: ToolResultStatus::Success,
        summary_text: Some(format!("patched {}", paths.join(", "))),
        input_coercion: None,
        result: Some(serde_json::json!({
            "changed_paths": paths,
        })),
        error: None,
    };
    let rendered = serde_json::to_string(&envelope).unwrap();
    let mut assistant_blocks = Vec::new();
    let mut text_blocks = Vec::new();
    if !assistant_text.is_empty() {
        assistant_blocks.push(ModelBlock::Text {
            text: assistant_text.to_string(),
        });
        text_blocks.push(assistant_text.to_string());
    }
    assistant_blocks.push(ModelBlock::ToolUse {
        id: call.id.clone(),
        name: call.name.clone(),
        input: call.input.clone(),
        kind: holon_provider::provider::ModelToolCallKind::Function,
        provider_data: None,
    });
    let tool_results = vec![ToolResultBlock {
        tool_use_id: call.id.clone(),
        content: rendered,
        is_error: false,
        error: None,
    }];
    TurnRoundRecord {
        inference_time: Some(format!("time-r{round}")),
        round,
        estimated_tokens: build_round_estimated_tokens(&assistant_blocks, &tool_results, &[]),
        assistant_blocks,
        text_blocks,
        tool_calls: vec![call],
        tool_results,
        tool_result_envelopes: vec![envelope],
        follow_up_user_texts: Vec::new(),
        runtime_control_texts: Vec::new(),
        output_limit_recovery_continuation: false,
    }
}

fn find_recap_text(conversation: &[ConversationMessage]) -> Option<String> {
    conversation.iter().find_map(|msg| match msg {
        ConversationMessage::UserText(text)
            if text.starts_with("Turn-local recap for older completed rounds") =>
        {
            Some(text.clone())
        }
        _ => None,
    })
}

#[test]
fn thirty_plus_round_prompt_budget_hysteresis_freezes_recap_for_ten_plus_rounds() {
    let frame = fixture_prompt_frame();
    let request_prompt_budget = 16_000;
    let compaction_trigger_budget = request_prompt_budget * 85 / 100; // 13,600
    let target_budget = request_prompt_budget * 55 / 100; // 8,800
    let constraints = TurnLocalCompactionConstraints::default();
    let mut active_cut = ActiveCompactionCut::default();
    let mut rounds = Vec::new();

    let mut cut_advance_rounds = Vec::new();
    let mut epoch1_recap: Option<String> = None;
    let mut epoch1_frozen_streak = 0usize;
    let mut max_frozen_streak = 0usize;

    // Each round adds ~380 tokens (~1,500 chars) so crossing 85% takes ~34 rounds
    // or ~360 tokens -> let's use ~500 tokens/round over 45 rounds so we see multiple
    // clean hysteresis steps with 10+ frozen rounds between cuts!
    for round in 1..=45 {
        let assistant_text = format!(
            "Analyzing step {round} with structured progress details. {}",
            "analysis ".repeat(20)
        );
        let payload = format!("step-{round}-stdout-").repeat(85);
        rounds.push(exec_tool_round(round, &assistant_text, &payload));

        let TurnLocalProjectionOutcome::Projection(projection) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget,
                    compaction_trigger_budget,
                    keep_recent_budget: 3_000,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(&format!("now-r{}", round + 1)),
                &constraints,
                &mut active_cut,
                |estimate, _| estimate.original_tokens,
            )
        else {
            panic!("round {round} projection must fit");
        };

        // Never inject retired synchronous RuntimeCheckpoint prompts.
        assert!(
            !projection.conversation.iter().any(|msg| match msg {
                ConversationMessage::UserText(text) =>
                    text.contains("full progress checkpoint request")
                        || text.contains("delta progress checkpoint request"),
                _ => false,
            }),
            "synchronous RuntimeCheckpoint prompt must never be injected"
        );

        if projection.cut_advanced {
            cut_advance_rounds.push(round);
            let stats = projection
                .compaction
                .as_ref()
                .expect("cut advance must report compaction stats");
            assert_eq!(stats.trigger_reason, "estimated_tokens_exceeded_trigger");
            assert!(
                stats.projected_estimated_tokens <= target_budget,
                "round {round} cut advance must drop usage ({}) to <= 55% target ({})",
                stats.projected_estimated_tokens,
                target_budget
            );
            if active_cut.epoch == 1 {
                epoch1_recap = find_recap_text(&projection.conversation);
                assert!(epoch1_recap.is_some());
                epoch1_frozen_streak = 0;
            }
        } else if active_cut.epoch == 1 {
            let current_recap = find_recap_text(&projection.conversation);
            assert_eq!(
                current_recap, epoch1_recap,
                "round {round}: frozen_recap must remain 100% byte-identical within epoch 1"
            );
            epoch1_frozen_streak += 1;
            max_frozen_streak = max_frozen_streak.max(epoch1_frozen_streak);
        }
    }

    assert!(
        !cut_advance_rounds.is_empty(),
        "45-round turn must cross 85% trigger at least once"
    );
    // No consecutive rounds may re-compact back-to-back.
    for pair in cut_advance_rounds.windows(2) {
        assert!(
            pair[1] - pair[0] >= 10,
            "hysteresis must separate compaction cuts by 10+ rounds, got {cut_advance_rounds:?}"
        );
    }
    assert!(
        max_frozen_streak >= 10,
        "expected >= 10 consecutive byte-frozen rounds after epoch 1 cut, got {max_frozen_streak} (cuts={cut_advance_rounds:?})"
    );
}

#[test]
fn thirty_plus_round_tool_output_hysteresis_freezes_recap_for_ten_plus_rounds() {
    let frame = fixture_prompt_frame();
    // High total prompt budget so active-tail cumulative tool output triggers first.
    let request_prompt_budget = 200_000;
    let compaction_trigger_budget = request_prompt_budget * 85 / 100;
    let active_tail_tool_trigger = 8_000;
    let active_tail_tool_target = active_tail_tool_trigger * 55 / 100; // 4,400
    let constraints = TurnLocalCompactionConstraints::default();
    let mut active_cut = ActiveCompactionCut::default();
    let mut rounds = Vec::new();

    let mut cut_advance_rounds = Vec::new();
    let mut epoch1_recap: Option<String> = None;
    let mut epoch1_frozen_streak = 0usize;

    // Each round has ~320 tokens of tool output -> ~26 rounds to reach 8,000,
    // drops to <= 4,400 (~13 rounds remaining), then ~11+ frozen append-only rounds!
    for round in 1..=45 {
        let payload = format!("tool-out-{round:02}-").repeat(85);
        rounds.push(exec_tool_round(round, "Running tool.", &payload));

        let TurnLocalProjectionOutcome::Projection(projection) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget,
                    compaction_trigger_budget,
                    keep_recent_budget: 30_000,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(active_tail_tool_trigger),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(&format!("now-r{}", round + 1)),
                &constraints,
                &mut active_cut,
                |estimate, _| estimate.original_tokens,
            )
        else {
            panic!("round {round} projection must fit");
        };

        if projection.cut_advanced {
            cut_advance_rounds.push(round);
            let stats = projection
                .compaction
                .as_ref()
                .expect("tool output cut advance must emit compaction stats");
            assert_eq!(stats.trigger_reason, "tool_output_budget_exceeded");
            assert!(
                stats.active_tail_tool_output_estimated_tokens <= active_tail_tool_target,
                "round {round}: active-tail tool output ({}) must drop to <= target ({})",
                stats.active_tail_tool_output_estimated_tokens,
                active_tail_tool_target
            );
            if active_cut.epoch == 1 {
                epoch1_recap = find_recap_text(&projection.conversation);
                assert!(epoch1_recap.is_some());
                epoch1_frozen_streak = 0;
            }
        } else if active_cut.epoch == 1 {
            assert_eq!(
                find_recap_text(&projection.conversation),
                epoch1_recap,
                "round {round}: frozen_recap must stay byte-identical within epoch 1"
            );
            assert!(
                projection.compaction.is_none(),
                "steady-state rounds inside a frozen epoch must not re-emit compaction"
            );
            epoch1_frozen_streak += 1;
        }
    }

    assert!(
        !cut_advance_rounds.is_empty(),
        "must trigger active-tail tool output compaction"
    );
    for pair in cut_advance_rounds.windows(2) {
        assert!(
            pair[1] - pair[0] >= 10,
            "tool-output hysteresis must avoid back-to-back re-compaction: {cut_advance_rounds:?}"
        );
    }
    assert!(
        epoch1_frozen_streak >= 10,
        "expected >= 10 byte-frozen rounds after tool-output cut, got {epoch1_frozen_streak}"
    );
}

#[test]
fn frozen_recap_carries_apply_patch_footprint_and_tool_receipts_across_cut_advances() {
    let frame = fixture_prompt_frame();
    let request_prompt_budget = 6_000;
    let compaction_trigger_budget = request_prompt_budget * 85 / 100; // 5,100
    let constraints = TurnLocalCompactionConstraints::default();
    let mut active_cut = ActiveCompactionCut::default();

    let mut rounds = vec![
        apply_patch_round(
            1,
            "Patched initial file.",
            &["crates/holon-context/src/alpha.rs"],
        ),
        exec_tool_round(2, "Inspecting logs.", &"log-line-".repeat(260)),
        exec_tool_round(3, "More logs.", &"log-line-".repeat(260)),
        exec_tool_round(4, "Still inspecting.", &"log-line-".repeat(260)),
        exec_tool_round(5, "Approaching budget.", &"log-line-".repeat(260)),
        exec_tool_round(6, "Near trigger.", &"log-line-".repeat(260)),
        exec_tool_round(7, "Near trigger.", &"log-line-".repeat(260)),
        exec_tool_round(8, "Continuing.", &"heavy-payload-".repeat(280)),
        exec_tool_round(9, "Checking output.", &"heavy-payload-".repeat(280)),
        exec_tool_round(10, "Cross trigger now.", &"heavy-payload-".repeat(280)),
    ];

    let TurnLocalProjectionOutcome::Projection(epoch1) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget,
                compaction_trigger_budget,
                keep_recent_budget: 1_000,
                tool_output_budget: 2_500,
                output_headroom_input_ceiling: None,
                calibrated_positive_delta_tokens: 0,
                active_tail_tool_output_trigger: Some(usize::MAX),
                remote_window_effective_tokens: None,
            },
            None,
            Some("now"),
            &constraints,
            &mut active_cut,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected epoch 1 compaction");
    };
    assert!(epoch1.cut_advanced);
    assert_eq!(active_cut.epoch, 1);
    let recap1 = find_recap_text(&epoch1.conversation).expect("epoch 1 recap");
    assert!(
        recap1.contains("crates/holon-context/src/alpha.rs"),
        "ApplyPatch footprint must be included in epoch 1 recap: {recap1}"
    );

    for round in 11..=20 {
        rounds.push(exec_tool_round(round, "", &"pure-tool-output-".repeat(240)));
    }
    let TurnLocalProjectionOutcome::Projection(epoch2) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget,
                compaction_trigger_budget,
                keep_recent_budget: 1_000,
                tool_output_budget: 2_500,
                output_headroom_input_ceiling: None,
                calibrated_positive_delta_tokens: 0,
                active_tail_tool_output_trigger: Some(usize::MAX),
                remote_window_effective_tokens: None,
            },
            None,
            Some("now"),
            &constraints,
            &mut active_cut,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected epoch 2 compaction");
    };
    assert!(epoch2.cut_advanced);
    assert_eq!(active_cut.epoch, 2);
    let recap2 = find_recap_text(&epoch2.conversation).expect("epoch 2 recap");
    assert!(
        recap2.contains("crates/holon-context/src/alpha.rs"),
        "ApplyPatch modified file from Round 1 must survive second cut advance: {recap2}"
    );
}

#[test]
fn ordinary_assistant_text_flows_through_frozen_recap_without_special_parsing() {
    let frame = fixture_prompt_frame();
    let mut active_cut = ActiveCompactionCut::default();
    let rounds = vec![
        exec_tool_round(1, "First untagged note.", &"x".repeat(2_000)),
        exec_tool_round(2, "Second untagged note.", &"y".repeat(2_000)),
        exec_tool_round(3, "Third tail note.", &"z".repeat(100)),
    ];
    let constraints = TurnLocalCompactionConstraints {
        min_compacted_rounds: 2,
        max_exact_tail_rounds: None,
        round_tool_output_budgets: BTreeMap::new(),
    };
    let TurnLocalProjectionOutcome::Projection(proj) = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 20_000,
            compaction_trigger_budget: 17_000,
            keep_recent_budget: 5_000,
            tool_output_budget: 2_500,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut active_cut,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected projection");
    };
    assert!(proj.cut_advanced);
    let recap = find_recap_text(&proj.conversation).expect("recap");
    assert!(recap.contains("First untagged note."));
    assert!(recap.contains("Second untagged note."));
}

#[test]
fn degraded_last_round_only_trims_assistant_text_and_never_corrupts_tool_result_json() {
    let valid_json = serde_json::json!({
        "tool_name": "ExecCommand",
        "status": "success",
        "result": { "exit_status": 0, "payload": "structured_json_must_stay_intact" }
    })
    .to_string();
    let round = fixture_round_with_large_tool_result(
        1,
        &"verbose assistant narration ".repeat(400),
        &valid_json,
    );
    let (messages, trimmed) = degraded_round_messages(&round, 150);
    assert!(trimmed, "assistant text must be trimmed");
    let tool_result = messages
        .iter()
        .find_map(|msg| match msg {
            ConversationMessage::UserToolResults(results) => results.first(),
            _ => None,
        })
        .expect("tool result must remain present");
    assert_eq!(
        tool_result.content, valid_json,
        "ToolResultBlock content must never be raw-truncated"
    );
    assert!(serde_json::from_str::<Value>(&tool_result.content).is_ok());
}

#[test]
fn cut_already_at_max_cut_does_not_fabricate_noop_epoch_advance() {
    let frame = fixture_prompt_frame();
    let rounds = vec![
        exec_tool_round(1, "Round 1", &"a".repeat(2_000)),
        exec_tool_round(2, "Round 2", &"b".repeat(2_000)),
    ];
    let mut active_cut = ActiveCompactionCut {
        cut_round: 1,
        epoch: 3,
        frozen_recap: "Turn-local recap for older completed rounds (runtime-generated deterministic summary):\n- Round 1: compact".into(),
    };
    let constraints = TurnLocalCompactionConstraints::default();

    // Trigger is exceeded (prompt_budget=4000, trigger=600) while active_cut is already
    // at max_cut = rounds.len() - 1 = 1 and still fits hard_effective_budget.
    let TurnLocalProjectionOutcome::Projection(proj) = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 4_000,
            compaction_trigger_budget: 600,
            keep_recent_budget: 200,
            tool_output_budget: 2_500,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        None,
        Some("now"),
        &constraints,
        &mut active_cut,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected projection");
    };
    assert!(
        !proj.cut_advanced,
        "already at max_cut must not advance cut"
    );
    assert_eq!(active_cut.cut_round, 1);
    assert_eq!(active_cut.epoch, 3, "epoch must not bump on no-op cut");
    assert!(proj.compaction.is_none());
}

#[test]
fn assistant_protocol_looking_text_is_transparent_in_frozen_recap() {
    let frame = fixture_prompt_frame();
    let mut active_cut = ActiveCompactionCut::default();
    let constraints = TurnLocalCompactionConstraints {
        min_compacted_rounds: 1,
        ..Default::default()
    };

    // Assistant text that looks like the retired `<state_anchor>` protocol must
    // flow through unchanged, without any special framing or parsing.
    let rounds = vec![
        exec_tool_round(
            1,
            "before <state_anchor>\nGoal: plain literal\n</state_anchor> after",
            &"x".repeat(400),
        ),
        exec_tool_round(2, "Ordinary prose in round 2.", &"y".repeat(400)),
        exec_tool_round(3, "Latest tail.", &"z".repeat(200)),
    ];
    let TurnLocalProjectionOutcome::Projection(proj) = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 20_000,
            compaction_trigger_budget: 17_000,
            keep_recent_budget: 5_000,
            tool_output_budget: 2_500,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut active_cut,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected projection");
    };
    let recap = find_recap_text(&proj.conversation).expect("recap");
    assert!(recap.contains("<state_anchor>") || recap.contains("before <state_anchor>"));
}

#[test]
fn footprint_block_is_bounded_and_filters_failed_work_item_calls() {
    let frame = fixture_prompt_frame();
    let mut rounds = Vec::new();
    for idx in 1..=30 {
        let path = format!("crates/very/long/module/path/file_{idx:02}.rs");
        let mut round = apply_patch_round(idx, "", &[&path]);
        // Add a failed WorkItem call and a successful WorkItem call on alternating rounds.
        let status = if idx % 2 == 0 {
            ToolResultStatus::Success
        } else {
            ToolResultStatus::Error
        };
        round.tool_result_envelopes.push(ToolResultEnvelope {
            tool_name: "UpdateWorkItem".into(),
            status: status.clone(),
            summary_text: Some(if status == ToolResultStatus::Success {
                format!("updated wi_{idx}")
            } else {
                "failed update must not appear in footprint".into()
            }),
            input_coercion: None,
            result: Some(serde_json::json!({ "work_item_id": format!("wi_{idx}") })),
            error: (status == ToolResultStatus::Error).then(|| {
                holon_tools::ToolError::new(
                    "invalid_state",
                    "failed update must not appear in footprint",
                )
            }),
        });
        rounds.push(round);
    }
    rounds.push(exec_tool_round(31, "Tail round.", "ok"));

    let mut active_cut = ActiveCompactionCut::default();
    let constraints = TurnLocalCompactionConstraints {
        min_compacted_rounds: 30,
        ..Default::default()
    };
    let TurnLocalProjectionOutcome::Projection(proj) = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 2_400,
            compaction_trigger_budget: 2_040,
            keep_recent_budget: 400,
            tool_output_budget: 2_500,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut active_cut,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected projection");
    };
    let recap = find_recap_text(&proj.conversation).expect("recap");
    let footprint_section = recap
        .split("[Changed files and work item footprint]")
        .nth(1)
        .and_then(|rest| rest.split("\n- Older compacted rounds").next())
        .expect("bounded footprint section must be present");
    assert!(
        footprint_section.contains("latest 24 of 30"),
        "file footprint must be bounded: {footprint_section}"
    );
    assert!(
        footprint_section.contains("latest 12 of 15"),
        "only the 15 successful WorkItem mutations should be counted and bounded: {footprint_section}"
    );
    assert!(
        !footprint_section.contains("failed update must not appear in footprint"),
        "failed WorkItem calls must not be recorded in footprint: {footprint_section}"
    );
}

#[test]
fn footprint_block_preserves_nested_work_item_objective_and_active_in_turn_focus() {
    let frame = fixture_prompt_frame();
    let mut round1 = exec_tool_round(1, "", "inbox read ok");
    round1.tool_calls = vec![ToolCall {
        id: "call_create".into(),
        name: "CreateWorkItem".into(),
        input: serde_json::json!({
            "objective": "Review & merge holon-run/holon PR #5719: fix quota incidents"
        }),
    }];
    round1.tool_result_envelopes = vec![ToolResultEnvelope {
        tool_name: "CreateWorkItem".into(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({
            "work_item": {
                "id": "work_pr_5719",
                "objective": "Review & merge holon-run/holon PR #5719: fix quota incidents",
                "state": "open",
                "plan_status": "ready",
                "is_current": false
            }
        })),
        error: None,
    }];

    let mut round2 = exec_tool_round(2, "", "picked");
    round2.tool_calls = vec![ToolCall {
        id: "call_pick".into(),
        name: "PickWorkItem".into(),
        input: serde_json::json!({ "work_item_id": "work_pr_5719" }),
    }];
    round2.tool_result_envelopes = vec![ToolResultEnvelope {
        tool_name: "PickWorkItem".into(),
        status: ToolResultStatus::Success,
        summary_text: Some("Selected work item work_pr_5719; terminal_transition=false.".into()),
        input_coercion: None,
        result: Some(serde_json::json!({
            "current_work_item_id": "work_pr_5719",
            "terminal_transition": false,
            "current_work_item": {
                "id": "work_pr_5719",
                "objective": "Review & merge holon-run/holon PR #5719: fix quota incidents",
                "state": "Open",
                "plan_status": "Ready"
            }
        })),
        error: None,
    }];

    let mut rounds = vec![round1, round2];
    for idx in 3..=10 {
        rounds.push(exec_tool_round(idx, "", "diff chunk output"));
    }

    let mut active_cut = ActiveCompactionCut::default();
    let constraints = TurnLocalCompactionConstraints {
        min_compacted_rounds: 6,
        ..Default::default()
    };
    let TurnLocalProjectionOutcome::Projection(proj) = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 2_400,
            compaction_trigger_budget: 2_040,
            keep_recent_budget: 400,
            tool_output_budget: 2_500,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut active_cut,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected projection");
    };
    let recap = find_recap_text(&proj.conversation).expect("recap");
    assert!(
        recap.contains("- Active WorkItem in this turn (supersedes frozen turn-start current_work_item snapshot; reuse instead of creating a duplicate): id=work_pr_5719 objective=\"Review & merge holon-run/holon PR #5719: fix quota incidents\""),
        "recap must explicitly surface active in-turn WorkItem focus and objective: {recap}"
    );
    assert!(
        recap.contains("Round 1: CreateWorkItem id=work_pr_5719 state=open plan_status=ready objective=\"Review & merge holon-run/holon PR #5719: fix quota incidents\""),
        "CreateWorkItem must not degrade to bare 'CreateWorkItem completed': {recap}"
    );
    assert!(
        recap.contains("Round 2: PickWorkItem selected id=work_pr_5719"),
        "PickWorkItem receipt must preserve selected id and objective: {recap}"
    );

    // Completing the WorkItem without a continuation target clears the active focus line.
    let mut complete_round = exec_tool_round(11, "", "completed");
    complete_round.tool_calls = vec![ToolCall {
        id: "call_complete".into(),
        name: "CompleteWorkItem".into(),
        input: serde_json::json!({ "work_item_id": "work_pr_5719" }),
    }];
    complete_round.tool_result_envelopes = vec![ToolResultEnvelope {
        tool_name: "CompleteWorkItem".into(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({
            "completed_transition": true,
            "work_item": {
                "id": "work_pr_5719",
                "objective": "Review & merge holon-run/holon PR #5719: fix quota incidents",
                "state": "completed",
                "plan_status": "ready"
            }
        })),
        error: None,
    }];
    rounds.push(complete_round);
    rounds.push(exec_tool_round(12, "", "post-complete tail"));

    let mut cut_after_complete = ActiveCompactionCut::default();
    let constraints_after_complete = TurnLocalCompactionConstraints {
        min_compacted_rounds: 11,
        ..Default::default()
    };
    let TurnLocalProjectionOutcome::Projection(proj_after) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget: 2_400,
                compaction_trigger_budget: 2_040,
                keep_recent_budget: 400,
                tool_output_budget: 2_500,
                output_headroom_input_ceiling: None,
                calibrated_positive_delta_tokens: 0,
                active_tail_tool_output_trigger: Some(usize::MAX),
                remote_window_effective_tokens: None,
            },
            None,
            None,
            &constraints_after_complete,
            &mut cut_after_complete,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected projection after completion");
    };
    let recap_after = find_recap_text(&proj_after.conversation).expect("recap after complete");
    assert!(
        !recap_after.contains("- Active WorkItem in this turn"),
        "completed WorkItem without resumed continuation must clear active focus banner: {recap_after}"
    );
    assert!(
        recap_after.contains("Round 11: CompleteWorkItem id=work_pr_5719 state=completed"),
        "CompleteWorkItem receipt must record completed state and id: {recap_after}"
    );
}

#[test]
fn large_window_multi_cut_caps_frozen_recap_at_16k_evicting_oldest_while_keeping_footprint_and_recent_refs(
) {
    let frame = fixture_prompt_frame();
    // Simulate a 1M-window model (`default_active_tail_tool_output_trigger` = 40k -> 22k target).
    let request_prompt_budget = 996_147;
    let compaction_trigger_budget = 996_147;
    let keep_recent_budget = 378_535;
    let constraints = TurnLocalCompactionConstraints::default();
    let mut active_cut = ActiveCompactionCut::default();

    let mut rounds = Vec::new();

    // Round 1: early ApplyPatch footprint that must survive after early receipt lines are evicted.
    rounds.push(apply_patch_round(
        1,
        "Established early contract file.",
        &["crates/holon-context/src/early_contract.rs"],
    ));

    // Round 2: active WorkItem focus that must also survive in footprint.
    let mut wi_round = exec_tool_round(2, "Created and focused WorkItem.", "ok");
    wi_round.tool_calls = vec![ToolCall {
        id: "call_wi_create".into(),
        name: "CreateWorkItem".into(),
        input: serde_json::json!({
            "objective": "Cap frozen_recap at 16k on large-window turns"
        }),
    }];
    wi_round.tool_result_envelopes = vec![ToolResultEnvelope {
        tool_name: "CreateWorkItem".into(),
        status: ToolResultStatus::Success,
        summary_text: None,
        input_coercion: None,
        result: Some(serde_json::json!({
            "work_item": {
                "id": "work_cap_5880",
                "objective": "Cap frozen_recap at 16k on large-window turns",
                "state": "open",
                "plan_status": "ready",
                "is_current": true
            }
        })),
        error: None,
    }];
    rounds.push(wi_round);

    // Round 3: real operator follow-up interjection that must remain preserved outside frozen_recap.
    let mut follow_up_round = exec_tool_round(3, "Continuing with live follow-up.", "ack");
    follow_up_round
        .follow_up_user_texts
        .push("REAL_OPERATOR_INTERJECTION_ROUND_3".to_string());
    rounds.push(follow_up_round);

    let mut cut_rounds = Vec::new();
    let mut current_epoch_recap: Option<String> = None;
    let mut frozen_append_checks = 0usize;

    // Drive 220 tool-heavy rounds (~2,200 tool tokens/round -> ~20+ compaction epochs via 40k->22k trigger,
    // and ~110 tokens/recap line -> uncapped recap exceeds ~22,000+ tokens across multiple saturated cuts).
    for round in 4..=223 {
        let call = ToolCall {
            id: format!("exec_call_{round}"),
            name: "ExecCommand".to_string(),
            input: serde_json::json!({
                "cmd": format!("cargo test --package holon-context --test suite_{round:03} -- --nocapture")
            }),
        };
        let output_ref = format!("tool_execution:exec_r{round:03}:output");
        let stdout_body = format!("round-{round:03}-diagnostic-line-").repeat(320);
        let envelope = ToolResultEnvelope {
            tool_name: "ExecCommand".to_string(),
            status: ToolResultStatus::Success,
            summary_text: Some(format!(
                "completed exit_status=0 truncated=true step={round:03} detail={}",
                "summary_token ".repeat(10)
            )),
            input_coercion: None,
            result: Some(serde_json::json!({
                "outcome": "completed",
                "exit_status": 0,
                "truncated": true,
                "output_ref": output_ref,
                "stdout_preview": stdout_body,
            })),
            error: None,
        };
        let rendered = serde_json::to_string(&envelope).unwrap();
        let assistant_text = format!(
            "Round {round:03} verification step with bounded notes: {}",
            "observation ".repeat(14)
        );
        let assistant_blocks = vec![
            ModelBlock::Text {
                text: assistant_text.clone(),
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
        rounds.push(TurnRoundRecord {
            inference_time: Some(format!("time-r{round}")),
            round,
            estimated_tokens: build_round_estimated_tokens(&assistant_blocks, &tool_results, &[]),
            assistant_blocks,
            text_blocks: vec![assistant_text],
            tool_calls: vec![call],
            tool_results,
            tool_result_envelopes: vec![envelope],
            follow_up_user_texts: Vec::new(),
            runtime_control_texts: Vec::new(),
            output_limit_recovery_continuation: false,
        });

        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget,
                    compaction_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: None,
                    remote_window_effective_tokens: None,
                },
                None,
                Some(&format!("now-r{}", round + 1)),
                &constraints,
                &mut active_cut,
                |estimate, _| estimate.original_tokens,
            )
        else {
            panic!("round {round} projection must succeed");
        };

        if let Some(recap) = find_recap_text(&proj.conversation) {
            let recap_tokens = estimate_text_tokens(&recap);
            assert!(
                recap_tokens <= MAX_FROZEN_RECAP_BUDGET_TOKENS,
                "round {round} (epoch {}): frozen_recap ({recap_tokens} tokens) exceeded 16,000 cap",
                active_cut.epoch
            );
            if proj.cut_advanced {
                cut_rounds.push(round);
                current_epoch_recap = Some(recap);
            } else {
                assert_eq!(
                    Some(recap.as_str()),
                    current_epoch_recap.as_deref(),
                    "round {round}: frozen_recap must stay byte-identical within epoch {}",
                    active_cut.epoch
                );
                frozen_append_checks += 1;
            }
        }
    }

    assert!(
        cut_rounds.len() >= 15,
        "expected >= 15 tool-output hysteresis cuts across 223 rounds, got {cut_rounds:?}"
    );
    assert!(
        frozen_append_checks >= 150,
        "expected >= 150 in-epoch byte-identical append rounds, got {frozen_append_checks}"
    );

    // Confirm the uncapped recap for `rounds[..active_cut.cut_round]` would have exceeded 16,000 tokens
    // by a substantial margin across multiple post-saturation cut advances.
    let precomputed_lines: Vec<String> = rounds.iter().map(build_round_recap_line).collect();
    let uncapped = tool_summary::build_frozen_compacted_recap(
        &rounds,
        &precomputed_lines,
        0,
        active_cut.cut_round,
        500_000,
    );
    let uncapped_tokens = estimate_text_tokens(&uncapped.text);
    assert!(
        uncapped_tokens > MAX_FROZEN_RECAP_BUDGET_TOKENS + 4_000,
        "fixture must genuinely exceed 16k without the cap, got {uncapped_tokens} tokens"
    );

    let final_recap = current_epoch_recap.expect("final frozen recap");
    let final_recap_tokens = estimate_text_tokens(&final_recap);
    assert!(
        final_recap_tokens <= MAX_FROZEN_RECAP_BUDGET_TOKENS,
        "final recap must respect 16,000 token cap, got {final_recap_tokens}"
    );
    assert!(
        uncapped_tokens.saturating_sub(final_recap_tokens) >= 4_000,
        "16k cap must shed >= 4,000 tokens on identical trajectory (uncapped={uncapped_tokens}, capped={final_recap_tokens})"
    );
    assert!(
        final_recap.contains("- Older compacted rounds omitted from this recap due to budget: "),
        "oldest round receipts must be evicted with omission count once 16k cap is reached: {final_recap}"
    );
    assert!(
        !final_recap.contains("\n- Round 4: "),
        "early Round 4 tool receipt line must be evicted: {final_recap}"
    );
    // Recent compacted round just before `active_cut.cut_round` and its output_ref are preserved.
    let latest_compacted_round = active_cut.cut_round;
    let latest_ref = format!("tool_execution:exec_r{latest_compacted_round:03}:output");
    assert!(
        final_recap.contains(&format!("- Round {latest_compacted_round}: ")),
        "newest compacted round {latest_compacted_round} must be retained: {final_recap}"
    );
    assert!(
        final_recap.contains(&latest_ref),
        "newest compacted round output_ref {latest_ref} must be retained: {final_recap}"
    );
    // Early footprint (Round 1 ApplyPatch + Round 2 active WorkItem) survives in header footprint block.
    assert!(
        final_recap.contains("crates/holon-context/src/early_contract.rs"),
        "early ApplyPatch modified file must survive in footprint header: {final_recap}"
    );
    assert!(
        final_recap.contains("id=work_cap_5880"),
        "active WorkItem focus from Round 2 must survive in footprint header: {final_recap}"
    );

    // Final projection also preserves Round 3 operator follow-up outside frozen_recap.
    let TurnLocalProjectionOutcome::Projection(final_proj) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget,
                compaction_trigger_budget,
                keep_recent_budget,
                tool_output_budget: 2_500,
                output_headroom_input_ceiling: None,
                calibrated_positive_delta_tokens: 0,
                active_tail_tool_output_trigger: None,
                remote_window_effective_tokens: None,
            },
            None,
            Some("now-final"),
            &constraints,
            &mut active_cut,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("final projection must fit");
    };
    assert!(
        final_proj.conversation.iter().any(|msg| matches!(
            msg,
            ConversationMessage::UserText(text) if text == "REAL_OPERATOR_INTERJECTION_ROUND_3"
        )),
        "preserved operator follow-up must remain intact outside frozen_recap"
    );
}

#[test]
fn recap_cap_is_upper_bound_not_reservation_under_tight_budget_and_calibration() {
    let frame = fixture_prompt_frame();
    let baseline = estimate_projection_tokens(
        &frame,
        &[ConversationMessage::UserBlocks(
            frame.context_blocks.clone(),
        )],
    );
    let r1 = exec_tool_round(1, "Older step 1", &"older-1-".repeat(120));
    let r2 = exec_tool_round(2, "Older step 2", &"older-2-".repeat(120));
    let r3 = exec_tool_round(3, "Exact tail step 3", "short-tail");
    let rounds = vec![r1, r2, r3.clone()];
    let r3_tokens = exact_round_messages(&r3)
        .iter()
        .map(estimate_message_tokens)
        .sum::<usize>();

    // 1. Tight budget leaving ZERO room for recap (only baseline + last exact round + safety margin + 4 tokens):
    //    `16_000` must not act as a reservation; recap degrades to empty while the projection still succeeds.
    let tight_hard_budget = baseline + r3_tokens + 4;
    let tight_request_budget = tight_hard_budget + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;
    let mut active_cut = ActiveCompactionCut::default();
    let constraints = TurnLocalCompactionConstraints {
        min_compacted_rounds: 2,
        ..Default::default()
    };
    let TurnLocalProjectionOutcome::Projection(tight_proj) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget: tight_request_budget,
                compaction_trigger_budget: tight_request_budget * 85 / 100,
                keep_recent_budget: r3_tokens,
                tool_output_budget: 2_500,
                output_headroom_input_ceiling: None,
                calibrated_positive_delta_tokens: 0,
                active_tail_tool_output_trigger: Some(usize::MAX),
                remote_window_effective_tokens: None,
            },
            None,
            None,
            &constraints,
            &mut active_cut,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("tight budget that fits exact tail with empty recap must not fail");
    };
    assert!(tight_proj.cut_advanced);
    assert!(
        find_recap_text(&tight_proj.conversation).is_none(),
        "tight budget with < header headroom must allow empty recap rather than reserving 16k"
    );

    // 2. Same-epoch input calibration callback receives matching `active_cut.epoch` and hard budget still triggers BaselineOverBudget when minimum round cannot fit.
    let observed_epoch = std::cell::Cell::new(None);
    let r4 = exec_tool_round(4, "Appended round in same epoch", "ok");
    let rounds_four = vec![rounds[0].clone(), rounds[1].clone(), r3, r4];
    let generous_budget = tight_request_budget + 2_000;
    let _ = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds_four,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: generous_budget,
            compaction_trigger_budget: generous_budget * 85 / 100,
            keep_recent_budget: 1_500,
            tool_output_budget: 2_500,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &TurnLocalCompactionConstraints::default(),
        &mut active_cut,
        |estimate, epoch| {
            observed_epoch.set(Some(epoch));
            estimate.original_tokens
        },
    );
    assert_eq!(observed_epoch.get(), Some(active_cut.epoch));

    let impossible_budget = CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 10;
    let outcome = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds_four,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: impossible_budget,
            compaction_trigger_budget: impossible_budget,
            keep_recent_budget: 0,
            tool_output_budget: 2_500,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &TurnLocalCompactionConstraints::default(),
        &mut active_cut,
        |estimate, _| estimate.original_tokens,
    );
    assert!(
        matches!(outcome, TurnLocalProjectionOutcome::BaselineOverBudget(_)),
        "hard budget below minimum viable exact round must still return BaselineOverBudget"
    );
}

fn sized_prompt_frame(target_baseline_tokens: usize) -> ProviderPromptFrame {
    // `estimate_text_tokens` uses 4 ASCII bytes/token on bulk prose; calibrate directly
    // against `estimate_projection_tokens` so baseline hits `target_baseline_tokens` closely.
    let probe = "abcd".repeat(1_000);
    let probe_tokens = estimate_text_tokens(&probe).max(1);
    let total_quads = target_baseline_tokens.saturating_mul(1_000) / probe_tokens;
    let system_text = "abcd".repeat(total_quads / 2);
    let context_text = "efgh".repeat(total_quads - total_quads / 2);
    ProviderPromptFrame::structured(
        &system_text,
        vec![PromptContentBlock {
            text: system_text.clone(),
            stability: crate::PromptStability::Stable,
            cache_breakpoint: true,
        }],
        vec![PromptContentBlock {
            text: context_text,
            stability: crate::PromptStability::AgentScoped,
            cache_breakpoint: true,
        }],
        None,
    )
}

#[test]
fn small_window_recap_budget_is_monotonic_across_38614_and_bounded_by_16k() {
    let tools = vec![fixture_tool_spec("HeavyToolSurface", 18_000)];
    let tool_overhead = estimate_tool_specs_tokens(&tools);
    let fixed_deduction = tool_overhead + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;
    // Pin exact post-deduction soft trigger = 38,614 and hard ceiling = 51,958
    // (matching a 65,536 window with 8,192 output tokens and ~5,130 tool overhead).
    let compaction_trigger_budget = 38_614 + fixed_deduction;
    let headroom_ceiling = 51_958 + fixed_deduction;
    let request_prompt_budget = headroom_ceiling + 4_000; // Larger prompt budget must be bounded by `output_headroom_input_ceiling`.

    // Build 180 historical compacted rounds so uncapped recap content (> 18,000 tokens)
    // saturates whatever `recap_budget` is allocated, letting rendered recap size directly
    // observe the allocated cap without echoing internal formulas.
    let mut history_rounds = Vec::with_capacity(181);
    for idx in 1..=180 {
        history_rounds.push(exec_tool_round(
            idx,
            &format!(
                "Step {idx:03} detailed verification summary {}",
                "checkpoint ".repeat(14)
            ),
            &format!("artifact-line-{idx:03}-").repeat(40),
        ));
    }

    // 1. High-baseline small-window sweep across the 38,614 soft-trigger boundary:
    //    `baseline ~ 37,200`, fixed final round ~ 1,500 tokens (`baseline + min_tail > 38,614`),
    //    varying older tail round size so `fixed_plus_tail` at `cut = 180` sweeps strictly
    //    across `38,614` (`37,800 -> 38,400 -> 38,614 -> 38,850 -> 40,300 -> 43,500 -> 46,000 -> 50,000`).
    {
        let frame = sized_prompt_frame(36_200);
        let base_only = estimate_projection_tokens(
            &frame,
            &[ConversationMessage::UserBlocks(
                frame.context_blocks.clone(),
            )],
        );
        assert!(
            (35_500..=37_500).contains(&base_only),
            "unexpected baseline fixture size: {base_only}"
        );

        let mut observed_pairs: Vec<(usize, usize)> = Vec::new();
        for tail_words in [
            220usize, 500, 620, 720, 840, 1_550, 3_100, 4_400, 6_200, 7_000,
        ] {
            let tail_round =
                exec_tool_round(181, &"tail_tok ".repeat(tail_words), "compact-tail-stdout");
            let tail_tokens: usize = exact_round_messages(&tail_round)
                .iter()
                .map(estimate_message_tokens)
                .sum();
            let fixed_plus_tail = base_only + tail_tokens;
            if fixed_plus_tail >= 51_958 {
                continue;
            }
            let mut rounds = history_rounds.clone();
            rounds.push(tail_round);
            let mut active_cut = ActiveCompactionCut::default();
            let constraints = TurnLocalCompactionConstraints {
                min_compacted_rounds: 180,
                max_exact_tail_rounds: Some(1),
                ..Default::default()
            };
            let TurnLocalProjectionOutcome::Projection(proj) =
                build_turn_local_projection_with_hysteresis(
                    &frame,
                    &rounds,
                    &tools,
                    TurnLocalProjectionOptions {
                        request_prompt_budget,
                        compaction_trigger_budget,
                        keep_recent_budget: 16_000,
                        tool_output_budget: 20_000,
                        output_headroom_input_ceiling: Some(headroom_ceiling),
                        calibrated_positive_delta_tokens: 0,
                        active_tail_tool_output_trigger: Some(usize::MAX),
                        remote_window_effective_tokens: None,
                    },
                    None,
                    None,
                    &constraints,
                    &mut active_cut,
                    |est, _| est.original_tokens,
                )
            else {
                panic!("projection at fixed_plus_tail={fixed_plus_tail} must fit 51,958");
            };
            let recap_tokens = find_recap_text(&proj.conversation)
                .map(|text| estimate_text_tokens(&text))
                .unwrap_or(0);
            assert!(
                recap_tokens <= MAX_FROZEN_RECAP_BUDGET_TOKENS,
                "recap ({recap_tokens}) must never exceed 16,000"
            );
            let stats = proj.compaction.expect("compaction stats");
            assert!(
                stats.projected_estimated_tokens <= 51_958,
                "projected tokens ({}) must respect output_headroom_input_ceiling hard bound (51,958)",
                stats.projected_estimated_tokens
            );
            observed_pairs.push((fixed_plus_tail, recap_tokens));
        }

        assert!(
            observed_pairs.iter().any(|(x, _)| *x < 38_614)
                && observed_pairs.iter().any(|(x, _)| *x > 38_614),
            "sweep must straddle the 38,614 boundary: {observed_pairs:?}"
        );
        for window in observed_pairs.windows(2) {
            let (x1, r1) = window[0];
            let (x2, r2) = window[1];
            assert!(
                x1 < x2,
                "sweep must be strictly increasing in fixed_plus_tail"
            );
            assert!(
                r1 >= r2,
                "recap tokens must be monotonically non-increasing across {x1}->{x2} (straddling 38,614): got {r1} -> {r2} in {observed_pairs:?}"
            );
        }
    }

    // 2. Inverted-target moderate-baseline regime (`baseline ~ 27,000 > base_target ~ 25,099`,
    //    while `< 38,614` soft trigger):
    //    - Must derive a reachable low watermark above baseline and retain >= 2 exact tail rounds
    //      when 2 rounds fit below that watermark (not stuffing candidates to hard remaining and
    //      degenerating to `max_cut`).
    //    - Constraint-triggered sweep across 38,614 must also stay monotonically non-increasing.
    {
        let frame = sized_prompt_frame(27_000);
        let r1 = exec_tool_round(1, &"old_step ".repeat(2_200), &"out1-".repeat(900));
        let r2 = exec_tool_round(2, &"old_step ".repeat(2_200), &"out2-".repeat(900));
        let r3 = exec_tool_round(3, &"old_step ".repeat(2_200), &"out3-".repeat(900));
        let r4 = exec_tool_round(4, &"recent_a ".repeat(180), "tail-a");
        let r5 = exec_tool_round(5, &"recent_b ".repeat(180), "tail-b");
        let rounds = vec![r1, r2, r3, r4, r5];

        let mut active_cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget,
                    compaction_trigger_budget,
                    keep_recent_budget: 16_000,
                    tool_output_budget: 20_000,
                    output_headroom_input_ceiling: Some(headroom_ceiling),
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                None,
                &TurnLocalCompactionConstraints::default(),
                &mut active_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("inverted-target projection must succeed");
        };
        let stats = proj.compaction.expect("must compact across 38,614 trigger");
        assert!(
            stats.exact_tail_rounds >= 2,
            "target-seeking pass must retain >= 2 exact tail rounds instead of degenerating to max_cut, got {}",
            stats.exact_tail_rounds
        );
        assert!(
            stats.projected_estimated_tokens < 38_614,
            "projected tokens ({}) must drop below soft trigger (38,614)",
            stats.projected_estimated_tokens
        );

        // Single-request reliable positive calibration delta (`+9,067` tokens) must be
        // deducted once from the hard bound (`51,958 - 9,067 = 42,891`).
        let mut calibrated_cut = ActiveCompactionCut::default();
        let positive_delta = 9_067usize;
        let TurnLocalProjectionOutcome::Projection(cal_proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget,
                    compaction_trigger_budget,
                    keep_recent_budget: 16_000,
                    tool_output_budget: 20_000,
                    output_headroom_input_ceiling: Some(headroom_ceiling),
                    calibrated_positive_delta_tokens: positive_delta,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                None,
                &TurnLocalCompactionConstraints::default(),
                &mut calibrated_cut,
                |est, _| est.original_tokens + positive_delta,
            )
        else {
            panic!("calibrated projection must succeed");
        };
        let cal_stats = cal_proj.compaction.expect("calibrated compaction stats");
        assert!(
            cal_stats.projected_estimated_tokens + positive_delta <= 51_958,
            "projected ({}) + positive_delta ({positive_delta}) must fit 51,958 without overflow",
            cal_stats.projected_estimated_tokens
        );
    }
}

#[test]
fn high_baseline_small_window_trajectory_freezes_recap_within_epoch_and_grows_tail_while_keeping_tool_and_hard_triggers(
) {
    let tools = vec![fixture_tool_spec("HeavyToolSurface", 18_000)];
    let tool_overhead = estimate_tool_specs_tokens(&tools);
    let fixed_deduction = tool_overhead + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;
    let compaction_trigger_budget = 38_614 + fixed_deduction;
    let headroom_ceiling = 51_958 + fixed_deduction;
    let frame = sized_prompt_frame(37_200);
    let constraints = TurnLocalCompactionConstraints::default();
    let mut active_cut = ActiveCompactionCut::default();
    let mut rounds = Vec::new();

    // Baseline (~37,200) + 1 round (~1,600) already exceeds the 38,614 soft trigger.
    // Across Rounds 1..=6 (~1,600 tokens/round, tool output ~1,100 tokens/round, tool trigger = 4,500):
    // - Rounds 1..=4 keep tool output <= 4,500 and total <= 51,958 -> NO epoch churn!
    // - Round 5 crosses active_tail_tool_output_trigger (4,500) -> advances cut ONCE (`epoch = 1`)!
    // - Rounds 6..=8 stay in `epoch = 1` with 100% byte-frozen `frozen_recap` while `exact_tail_rounds` grows!
    let mut epochs = Vec::new();
    let mut epoch1_recap: Option<String> = None;
    let mut epoch1_tail_lengths = Vec::new();

    for round in 1..=8 {
        rounds.push(exec_tool_round(
            round,
            &format!("Round {round} progress {}", "note ".repeat(80)),
            &format!("tool-payload-r{round}-").repeat(180),
        ));
        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: headroom_ceiling,
                    compaction_trigger_budget,
                    keep_recent_budget: 16_000,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: Some(headroom_ceiling),
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(4_500),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(&format!("now-r{round}")),
                &constraints,
                &mut active_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("round {round} projection must succeed");
        };
        epochs.push(active_cut.epoch);
        let tail_len = rounds.len().saturating_sub(active_cut.cut_round);
        if active_cut.epoch == 1 {
            let recap =
                find_recap_text(&proj.conversation).expect("epoch 1 must emit frozen_recap");
            if proj.cut_advanced {
                epoch1_recap = Some(recap);
            } else {
                assert_eq!(
                    Some(recap.as_str()),
                    epoch1_recap.as_deref(),
                    "round {round}: frozen_recap must stay byte-identical across high-baseline rounds in epoch 1"
                );
            }
            epoch1_tail_lengths.push(tail_len);
        }
    }

    assert_eq!(
        epochs[0], 0,
        "initial high-baseline round within hard bound must not churn epoch: {epochs:?}"
    );
    assert!(
        epochs.iter().filter(|&&e| e == 0).count() >= 3,
        "uncompacted high-baseline window must grow across multiple rounds before tool/hard trigger: {epochs:?}"
    );
    assert!(
        epoch1_tail_lengths.len() >= 3
            && epoch1_tail_lengths.last().copied().unwrap_or(0)
                > epoch1_tail_lengths.first().copied().unwrap_or(0),
        "epoch 1 must stay byte-frozen across multiple rounds while exact tail grows: tail_lengths={epoch1_tail_lengths:?}, epochs={epochs:?}"
    );
}

#[test]
fn explicit_output_recovery_continuation_prefers_two_round_tail_and_degrades_cleanly_when_constrained_or_tight(
) {
    let frame = fixture_prompt_frame();
    let r1 = exec_tool_round(1, "Old step 1", &"old-1-".repeat(220));
    let r2 = exec_tool_round(2, "Old step 2", &"old-2-".repeat(220));
    let r3_tool = exec_tool_round(
        3,
        "Tool execution before truncation",
        &"MUST_KEEP_R3_TOOL_".repeat(90),
    );

    let recovery_prompt =
        "Output token limit hit. Continue exactly where you left off.".to_string();
    let mut r4_output_recovery = fixture_round(4, "");
    r4_output_recovery.assistant_blocks.clear();
    r4_output_recovery.text_blocks.clear();
    r4_output_recovery.runtime_control_texts = vec![recovery_prompt.clone()];
    r4_output_recovery.output_limit_recovery_continuation = true;
    r4_output_recovery.estimated_tokens = build_round_estimated_tokens_with_controls(
        &r4_output_recovery.assistant_blocks,
        &r4_output_recovery.tool_results,
        &r4_output_recovery.follow_up_user_texts,
        &r4_output_recovery.runtime_control_texts,
    );

    // Choose budgets so `[r1, r2, r3, r4]` exceeds trigger, `[r3, r4]` exceeds the 55% soft target
    // (`fallback_candidate` path!), YET `[r3, r4]` fits `hard_effective_budget`.
    let mut two_round_conv = vec![ConversationMessage::UserBlocks(
        frame.context_blocks.clone(),
    )];
    two_round_conv.extend(exact_round_messages(&r3_tool));
    two_round_conv.extend(exact_round_messages(&r4_output_recovery));
    let two_round_tokens = estimate_projection_tokens(&frame, &two_round_conv);
    let hard_budget = two_round_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 120;
    let trigger_budget = two_round_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS - 40;

    // 1. Explicit `output_limit_recovery_continuation = true` keeps 2 exact tail rounds (`[r3_tool, r4]`).
    {
        let rounds = vec![
            r1.clone(),
            r2.clone(),
            r3_tool.clone(),
            r4_output_recovery.clone(),
        ];
        let mut cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget: hard_budget,
                    compaction_trigger_budget: trigger_budget,
                    keep_recent_budget: 200,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                None,
                &TurnLocalCompactionConstraints::default(),
                &mut cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("2-round output recovery projection must fit");
        };
        let stats = proj.compaction.expect("must compact r1..r2");
        assert_eq!(
            stats.exact_tail_rounds, 2,
            "explicit output-limit recovery continuation must prefer 2 exact tail rounds when fitting"
        );
        let serialized = format!("{:?}", proj.conversation);
        assert!(
            serialized.contains("MUST_KEEP_R3_TOOL_"),
            "preceding round 3 tool output must remain in exact tail when 2 rounds fit"
        );
    }

    // 2. Non-recovery `runtime_control_texts` (`output_limit_recovery_continuation = false`,
    //    e.g. WaitFor corrective prompt) must NOT be misclassified as output recovery.
    {
        let mut r4_other_control = r4_output_recovery.clone();
        r4_other_control.output_limit_recovery_continuation = false;
        let rounds = vec![r1.clone(), r2.clone(), r3_tool.clone(), r4_other_control];
        let mut cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget: hard_budget,
                    compaction_trigger_budget: trigger_budget,
                    keep_recent_budget: 200,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                None,
                &TurnLocalCompactionConstraints::default(),
                &mut cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("control prompt projection must succeed");
        };
        let stats = proj.compaction.expect("must compact");
        assert_eq!(
            stats.exact_tail_rounds, 1,
            "generic runtime_control_texts without output_limit_recovery_continuation must not pin 2 tail rounds"
        );
    }

    // 3. Explicit constraint (`max_exact_tail_rounds = Some(1)`), existing `active_cut = 3`,
    //    or tight budget where 2 rounds cannot fit must all degrade cleanly to 1 round without
    //    blocking strict recovery.
    {
        let rounds = vec![
            r1.clone(),
            r2.clone(),
            r3_tool.clone(),
            r4_output_recovery.clone(),
        ];
        let strict = TurnLocalCompactionConstraints {
            max_exact_tail_rounds: Some(1),
            ..Default::default()
        };
        let mut cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(constrained_proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget: hard_budget,
                    compaction_trigger_budget: trigger_budget,
                    keep_recent_budget: 200,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                None,
                &strict,
                &mut cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("strict constraint must not be blocked by 2-round preference");
        };
        assert_eq!(
            constrained_proj
                .compaction
                .expect("stats")
                .exact_tail_rounds,
            1
        );

        let mut one_round_conv = vec![ConversationMessage::UserBlocks(
            frame.context_blocks.clone(),
        )];
        one_round_conv.extend(exact_round_messages(&r4_output_recovery));
        let tight_hard_budget = estimate_projection_tokens(&frame, &one_round_conv)
            + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
            + 20;
        assert!(tight_hard_budget < two_round_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS);
        let mut tight_cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(tight_proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget: tight_hard_budget,
                    compaction_trigger_budget: tight_hard_budget,
                    keep_recent_budget: 50,
                    tool_output_budget: 2_500,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                None,
                &TurnLocalCompactionConstraints::default(),
                &mut tight_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("tight budget must degrade cleanly from 2 tail rounds to 1");
        };
        assert_eq!(tight_proj.compaction.expect("stats").exact_tail_rounds, 1);
    }
}
