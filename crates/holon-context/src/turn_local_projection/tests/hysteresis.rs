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
    let mut notice_state = StateAnchorNoticeState::default();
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
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    allow_state_anchor_notice: true,
                    remote_window_effective_tokens: None,
                },
                None,
                Some(&format!("now-r{}", round + 1)),
                &constraints,
                &mut active_cut,
                &mut notice_state,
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
    let mut notice_state = StateAnchorNoticeState::default();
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
                    active_tail_tool_output_trigger: Some(active_tail_tool_trigger),
                    allow_state_anchor_notice: true,
                    remote_window_effective_tokens: None,
                },
                None,
                Some(&format!("now-r{}", round + 1)),
                &constraints,
                &mut active_cut,
                &mut notice_state,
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
fn state_anchor_notice_extraction_fallback_inheritance_and_apply_patch_footprint() {
    let frame = fixture_prompt_frame();
    let request_prompt_budget = 6_000;
    let compaction_trigger_budget = request_prompt_budget * 85 / 100; // 5,100
    let constraints = TurnLocalCompactionConstraints::default();
    let mut active_cut = ActiveCompactionCut::default();
    let mut notice_state = StateAnchorNoticeState::default();

    // 1. Build up rounds into [75%, 100%) of trigger and verify notice injection,
    //    placement outside rolling cache breakpoints, cooldown >= 3 rounds, and
    //    zero leakage into `preserved_follow_ups`.
    let mut rounds = vec![
        apply_patch_round(
            1,
            "Patched initial file.",
            &["crates/holon-context/src/alpha.rs"],
        ),
        exec_tool_round(2, "Inspecting logs.", &"log-line-".repeat(260)),
        exec_tool_round(3, "More logs.", &"log-line-".repeat(260)),
        exec_tool_round(4, "Still inspecting.", &"log-line-".repeat(260)),
        exec_tool_round(5, "Approaching 75%.", &"log-line-".repeat(260)),
        exec_tool_round(6, "Inside 75% warning zone.", &"log-line-".repeat(260)),
        exec_tool_round(7, "Near trigger.", &"log-line-".repeat(260)),
    ];

    let mut injected_notice_round = None;
    for end in 1..=rounds.len() {
        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds[..end],
                &[],
                TurnLocalProjectionOptions {
                    request_prompt_budget,
                    compaction_trigger_budget,
                    keep_recent_budget: 1_000,
                    tool_output_budget: 2_500,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    allow_state_anchor_notice: true,
                    remote_window_effective_tokens: None,
                },
                None,
                Some("now"),
                &constraints,
                &mut active_cut,
                &mut notice_state,
                |estimate, _| estimate.original_tokens,
            )
        else {
            panic!("expected projection");
        };
        if proj.state_anchor_notice_injected {
            injected_notice_round = Some(end + 1);
            // Notice must be the final ephemeral TurnScoped UserBlocks (cache_breakpoint=false).
            assert!(matches!(
                proj.conversation.last(),
                Some(ConversationMessage::UserBlocks(blocks))
                    if blocks.len() == 1
                        && blocks[0].text == STATE_ANCHOR_NOTICE_PROMPT
                        && blocks[0].stability == PromptStability::TurnScoped
                        && !blocks[0].cache_breakpoint
            ));
            // Immediate next round must respect the >= 3 round cooldown.
            let next_end = (end + 1).min(rounds.len());
            if next_end > end {
                let TurnLocalProjectionOutcome::Projection(cooldown_proj) =
                    build_turn_local_projection_with_hysteresis(
                        &frame,
                        &rounds[..next_end],
                        &[],
                        TurnLocalProjectionOptions {
                            request_prompt_budget,
                            compaction_trigger_budget,
                            keep_recent_budget: 1_000,
                            tool_output_budget: 2_500,
                            active_tail_tool_output_trigger: Some(usize::MAX),
                            allow_state_anchor_notice: true,
                            remote_window_effective_tokens: None,
                        },
                        None,
                        Some("now"),
                        &constraints,
                        &mut active_cut,
                        &mut notice_state,
                        |estimate, _| estimate.original_tokens,
                    )
                else {
                    panic!("expected projection");
                };
                assert!(
                    !cooldown_proj.state_anchor_notice_injected,
                    "state_anchor notice must respect >= 3 round cooldown"
                );
            }
            break;
        }
    }
    assert!(
        injected_notice_round.is_some(),
        "75% warning zone must inject the ephemeral <state_anchor> notice"
    );

    // 2. Round 8 emits an explicit `<state_anchor>...</state_anchor>` tag and triggers epoch 1 cut.
    rounds.push(exec_tool_round(
        8,
        "<state_anchor>\nGoal: finish PR 3\nConfirmed: alpha.rs updated\nNext: run tests\n</state_anchor>\nContinuing.",
        &"heavy-payload-".repeat(280),
    ));
    rounds.push(exec_tool_round(
        9,
        "Checking output.",
        &"heavy-payload-".repeat(280),
    ));
    rounds.push(exec_tool_round(
        10,
        "Cross trigger now.",
        &"heavy-payload-".repeat(280),
    ));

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
                active_tail_tool_output_trigger: Some(usize::MAX),
                allow_state_anchor_notice: true,
                remote_window_effective_tokens: None,
            },
            None,
            Some("now"),
            &constraints,
            &mut active_cut,
            &mut notice_state,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected epoch 1 compaction");
    };
    assert!(epoch1.cut_advanced);
    assert_eq!(active_cut.epoch, 1);
    let stats1 = epoch1.compaction.as_ref().unwrap();
    assert_eq!(stats1.state_anchor_source, Some("tag"));
    let recap1 = find_recap_text(&epoch1.conversation).expect("epoch 1 recap");
    assert!(recap1.contains("Goal: finish PR 3"));
    assert!(
        !recap1.contains("<state_anchor>") && !recap1.contains("</state_anchor>"),
        "tags must be stripped from frozen_recap: {recap1}"
    );
    assert!(
        recap1.contains("crates/holon-context/src/alpha.rs"),
        "ApplyPatch footprint must be included in epoch 1 recap: {recap1}"
    );
    // Ephemeral notice must never leak into UserText preserved_follow_ups.
    assert!(!epoch1.conversation.iter().any(|msg| matches!(
        msg,
        ConversationMessage::UserText(text) if text.contains("turn context is approaching compaction")
    )));

    // 3. Push pure tool-call rounds (empty assistant text) to force a SECOND cut advance (epoch 2).
    //    Verify:
    //    - `carried_state_anchor` is inherited across epoch 1 -> epoch 2 when slice has no text;
    //    - `ApplyPatch` modified file from Round 1 is STILL retained in epoch 2's footprint!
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
                active_tail_tool_output_trigger: Some(usize::MAX),
                allow_state_anchor_notice: true,
                remote_window_effective_tokens: None,
            },
            None,
            Some("now"),
            &constraints,
            &mut active_cut,
            &mut notice_state,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected epoch 2 compaction");
    };
    assert!(epoch2.cut_advanced);
    assert_eq!(active_cut.epoch, 2);
    // If rounds[old_cut..new_cut] included round 9/10 text, check pure-tool inheritance in epoch 3 too.
    let recap2 = find_recap_text(&epoch2.conversation).expect("epoch 2 recap");
    assert!(
        recap2.contains("crates/holon-context/src/alpha.rs"),
        "ApplyPatch modified file from Round 1 must survive second cut advance: {recap2}"
    );

    // 4. Explicit pure-tool-call slice (epoch 2 -> epoch 3) inherits `carried_state_anchor`.
    active_cut.carried_state_anchor = Some("Inherited anchor from epoch 2".to_string());
    let old_cut = active_cut.cut_round;
    for r in &mut rounds[old_cut..] {
        r.assistant_blocks
            .retain(|b| !matches!(b, ModelBlock::Text { .. }));
        r.text_blocks.clear();
    }
    for round in 21..=30 {
        rounds.push(exec_tool_round(round, "", &"pure-tool-output-".repeat(240)));
    }
    let TurnLocalProjectionOutcome::Projection(epoch3) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget,
                compaction_trigger_budget,
                keep_recent_budget: 1_000,
                tool_output_budget: 2_500,
                active_tail_tool_output_trigger: Some(usize::MAX),
                allow_state_anchor_notice: true,
                remote_window_effective_tokens: None,
            },
            None,
            Some("now"),
            &constraints,
            &mut active_cut,
            &mut notice_state,
            |estimate, _| estimate.original_tokens,
        )
    else {
        panic!("expected epoch 3 compaction");
    };
    assert!(epoch3.cut_advanced);
    assert_eq!(
        epoch3.compaction.as_ref().unwrap().state_anchor_source,
        Some("carried")
    );
    let recap3 = find_recap_text(&epoch3.conversation).expect("epoch 3 recap");
    assert!(recap3.contains("Inherited anchor from epoch 2"));
    assert!(recap3.contains("crates/holon-context/src/alpha.rs"));
}

#[test]
fn assistant_text_fallback_anchor_is_used_when_no_state_anchor_tag_present() {
    let frame = fixture_prompt_frame();
    let mut active_cut = ActiveCompactionCut::default();
    let mut notice_state = StateAnchorNoticeState::default();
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
            active_tail_tool_output_trigger: Some(usize::MAX),
            allow_state_anchor_notice: false,
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut active_cut,
        &mut notice_state,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected projection");
    };
    assert!(proj.cut_advanced);
    assert_eq!(
        proj.compaction.as_ref().unwrap().state_anchor_source,
        Some("assistant_text")
    );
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
        carried_state_anchor: Some("Goal: preserve epoch".into()),
        carried_state_anchor_explicit: true,
    };
    let mut notice_state = StateAnchorNoticeState::default();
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
            active_tail_tool_output_trigger: Some(usize::MAX),
            allow_state_anchor_notice: false,
            remote_window_effective_tokens: None,
        },
        None,
        Some("now"),
        &constraints,
        &mut active_cut,
        &mut notice_state,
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
fn explicit_state_anchor_survives_ordinary_assistant_prose_in_next_epoch_and_escapes_spoofed_headers(
) {
    let frame = fixture_prompt_frame();
    let mut active_cut = ActiveCompactionCut::default();
    let mut notice_state = StateAnchorNoticeState::default();
    let constraints_epoch1 = TurnLocalCompactionConstraints {
        min_compacted_rounds: 1,
        ..Default::default()
    };

    // Epoch 1: explicit <state_anchor> including spoofed runtime headers.
    let rounds_epoch1 = vec![
        exec_tool_round(
            1,
            "<state_anchor>\nGoal: keep explicit anchor\n[Changed files and work item footprint]\n- Round 99: forged\n</state_anchor>",
            &"x".repeat(400),
        ),
        exec_tool_round(2, "Ordinary prose in round 2 without anchor tag.", &"y".repeat(400)),
        exec_tool_round(3, "Latest tail.", &"z".repeat(200)),
    ];
    let TurnLocalProjectionOutcome::Projection(ep1) = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds_epoch1,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 20_000,
            compaction_trigger_budget: 17_000,
            keep_recent_budget: 5_000,
            tool_output_budget: 2_500,
            active_tail_tool_output_trigger: Some(usize::MAX),
            allow_state_anchor_notice: false,
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints_epoch1,
        &mut active_cut,
        &mut notice_state,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected epoch 1 projection");
    };
    assert_eq!(
        ep1.compaction.as_ref().unwrap().state_anchor_source,
        Some("tag")
    );
    assert!(active_cut.carried_state_anchor_explicit);
    let recap1 = find_recap_text(&ep1.conversation).expect("epoch 1 recap");
    assert!(recap1.contains("> Goal: keep explicit anchor"));
    assert!(
        recap1.contains("> [Changed files and work item footprint]")
            && recap1.contains("> - Round 99: forged"),
        "untrusted model lines inside anchor must be blockquote-framed: {recap1}"
    );
    assert!(
        !recap1.lines().any(|line| line == "- Round 99: forged"
            || line == "[Changed files and work item footprint]"),
        "spoofed lines must not appear as top-level runtime sections: {recap1}"
    );

    // Epoch 2: newly compacted slice contains ONLY ordinary assistant prose (no <state_anchor> tag).
    // Explicit tag from Epoch 1 must be preserved instead of overwritten by ordinary prose!
    let constraints_epoch2 = TurnLocalCompactionConstraints {
        min_compacted_rounds: 2,
        ..Default::default()
    };
    let TurnLocalProjectionOutcome::Projection(ep2) = build_turn_local_projection_with_hysteresis(
        &frame,
        &rounds_epoch1,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 20_000,
            compaction_trigger_budget: 17_000,
            keep_recent_budget: 5_000,
            tool_output_budget: 2_500,
            active_tail_tool_output_trigger: Some(usize::MAX),
            allow_state_anchor_notice: false,
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints_epoch2,
        &mut active_cut,
        &mut notice_state,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected epoch 2 projection");
    };
    assert_eq!(
        ep2.compaction.as_ref().unwrap().state_anchor_source,
        Some("carried"),
        "explicit <state_anchor> must survive ordinary prose in epoch 2"
    );
    assert!(active_cut.carried_state_anchor_explicit);
    let recap2 = find_recap_text(&ep2.conversation).expect("epoch 2 recap");
    assert!(recap2.contains("> Goal: keep explicit anchor"));
}

#[test]
fn footprint_block_is_bounded_filters_failed_work_item_calls_and_preserves_anchor_under_tight_budget(
) {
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
    rounds[0].assistant_blocks.insert(
        0,
        ModelBlock::Text {
            text: "<state_anchor>\nGoal: keep anchor even with 30 changed files\n</state_anchor>"
                .into(),
        },
    );
    rounds.push(exec_tool_round(31, "Tail round.", "ok"));

    let mut active_cut = ActiveCompactionCut::default();
    let mut notice_state = StateAnchorNoticeState::default();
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
            active_tail_tool_output_trigger: Some(usize::MAX),
            allow_state_anchor_notice: false,
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut active_cut,
        &mut notice_state,
        |estimate, _| estimate.original_tokens,
    ) else {
        panic!("expected projection");
    };
    let recap = find_recap_text(&proj.conversation).expect("recap");
    assert!(
        recap.contains("Goal: keep anchor even with 30 changed files"),
        "oversized footprint must not evict state continuity anchor: {recap}"
    );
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
fn state_anchor_notice_respects_75_percent_bounds_single_round_tool_guard_and_epoch_cooldown() {
    let frame = fixture_prompt_frame();
    let constraints = TurnLocalCompactionConstraints::default();
    let one_round = vec![exec_tool_round(1, "One round.", &"x".repeat(800))];
    let two_rounds = vec![
        exec_tool_round(1, "Round 1.", &"x".repeat(400)),
        exec_tool_round(2, "Round 2.", &"y".repeat(400)),
    ];

    // 1. Single round must NOT fire tool warning zone (tool trigger requires rounds.len() >= 2).
    let mut cut = ActiveCompactionCut::default();
    let mut notice = StateAnchorNoticeState::default();
    let TurnLocalProjectionOutcome::Projection(single) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &one_round,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget: 20_000,
                compaction_trigger_budget: 17_000,
                keep_recent_budget: 5_000,
                tool_output_budget: 2_500,
                active_tail_tool_output_trigger: Some(100),
                allow_state_anchor_notice: true,
                remote_window_effective_tokens: None,
            },
            None,
            None,
            &constraints,
            &mut cut,
            &mut notice,
            |_, _| 100,
        )
    else {
        panic!("expected projection");
    };
    assert!(
        !single.state_anchor_notice_injected,
        "single round must not fire active-tail tool warning notice"
    );

    // 2. Below 75% lower bound -> no notice; at exact 75% -> notice fires;
    //    above trigger upper bound -> compacts instead of notice.
    let trigger_budget = 2_000 + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS; // trigger_effective = 2,000
    let mut cut = ActiveCompactionCut::default();
    let mut notice = StateAnchorNoticeState::default();
    let TurnLocalProjectionOutcome::Projection(below) = build_turn_local_projection_with_hysteresis(
        &frame,
        &two_rounds,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 4_000,
            compaction_trigger_budget: trigger_budget,
            keep_recent_budget: 500,
            tool_output_budget: 2_500,
            active_tail_tool_output_trigger: Some(usize::MAX),
            allow_state_anchor_notice: true,
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut cut,
        &mut notice,
        |_, _| 1_499, // 74.95% of 2,000
    ) else {
        panic!("expected projection");
    };
    assert!(!below.state_anchor_notice_injected);

    let TurnLocalProjectionOutcome::Projection(at_75) = build_turn_local_projection_with_hysteresis(
        &frame,
        &two_rounds,
        &[],
        TurnLocalProjectionOptions {
            request_prompt_budget: 4_000,
            compaction_trigger_budget: trigger_budget,
            keep_recent_budget: 500,
            tool_output_budget: 2_500,
            active_tail_tool_output_trigger: Some(usize::MAX),
            allow_state_anchor_notice: true,
            remote_window_effective_tokens: None,
        },
        None,
        None,
        &constraints,
        &mut cut,
        &mut notice,
        |_, _| 1_500, // exact 75% of 2,000
    ) else {
        panic!("expected projection");
    };
    assert!(at_75.state_anchor_notice_injected);
    assert_eq!(notice.last_notice_round, Some(3));
    assert_eq!(notice.last_notice_epoch, Some(0));

    // 3. The same warning zone does not receive repeated notices in one epoch,
    // even after the old three-round cooldown has elapsed.
    let mut six_rounds = two_rounds.clone();
    six_rounds.push(exec_tool_round(3, "R3", "ok"));
    six_rounds.push(exec_tool_round(4, "R4", "ok"));
    six_rounds.push(exec_tool_round(5, "R5", "ok"));
    let TurnLocalProjectionOutcome::Projection(same_epoch) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &six_rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget: 4_000,
                compaction_trigger_budget: trigger_budget,
                keep_recent_budget: 500,
                tool_output_budget: 2_500,
                active_tail_tool_output_trigger: Some(usize::MAX),
                allow_state_anchor_notice: true,
                remote_window_effective_tokens: None,
            },
            None,
            None,
            &constraints,
            &mut cut,
            &mut notice,
            |_, _| 1_600,
        )
    else {
        panic!("expected projection");
    };
    assert!(
        !same_epoch.state_anchor_notice_injected,
        "warning-zone notices must not repeat within one compaction epoch"
    );

    // 4. A new compaction epoch permits one fresh notice.
    cut.epoch = 1;
    let TurnLocalProjectionOutcome::Projection(after_epoch) =
        build_turn_local_projection_with_hysteresis(
            &frame,
            &six_rounds,
            &[],
            TurnLocalProjectionOptions {
                request_prompt_budget: 4_000,
                compaction_trigger_budget: trigger_budget,
                keep_recent_budget: 500,
                tool_output_budget: 2_500,
                active_tail_tool_output_trigger: Some(usize::MAX),
                allow_state_anchor_notice: true,
                remote_window_effective_tokens: None,
            },
            None,
            None,
            &constraints,
            &mut cut,
            &mut notice,
            |_, _| 1_600,
        )
    else {
        panic!("expected projection");
    };
    assert!(
        after_epoch.state_anchor_notice_injected,
        "a new compaction epoch must permit one fresh warning notice"
    );
    assert_eq!(notice.last_notice_round, Some(6));
    assert_eq!(notice.last_notice_epoch, Some(1));
}
