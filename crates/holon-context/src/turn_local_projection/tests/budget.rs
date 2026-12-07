use super::*;

#[test]
fn inference_time_cannot_be_silently_dropped_to_fit_budget() {
    let frame = fixture_prompt_frame();
    let baseline = vec![ConversationMessage::UserBlocks(
        frame.context_blocks.clone(),
    )];
    let budget =
        estimate_projection_tokens(&frame, &baseline) + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;
    assert!(matches!(
        project_with_inference_time(&[], budget, &"time ".repeat(100)),
        TurnLocalProjectionOutcome::BaselineOverBudget(_)
    ));
}

#[test]
fn select_exact_tail_start_with_empty_rounds_returns_zero() {
    let rounds = Vec::new();
    assert_eq!(select_exact_tail_start(&rounds, 120), 0);
}

#[test]
fn select_exact_tail_start_with_zero_keep_recent_budget_keeps_minimum_tail() {
    let rounds = vec![
        fixture_round(1, "recent alpha"),
        fixture_round(2, "recent beta"),
        fixture_round(3, "recent gamma"),
        fixture_round(4, "recent delta"),
    ];

    assert_eq!(
        select_exact_tail_start(&rounds, 0),
        rounds.len() - MIN_EXACT_TAIL_ROUNDS
    );
}

#[test]
fn select_exact_tail_start_keeps_boundary_when_budget_equals_newest_round() {
    let rounds = vec![
        fixture_round(1, &"older ".repeat(10)),
        fixture_round(2, &"older ".repeat(11)),
        fixture_round(3, &"newest ".repeat(12)),
    ];
    let keep_recent_budget = estimate_round_tokens(rounds.last().unwrap());

    assert_eq!(
        select_exact_tail_start(&rounds, keep_recent_budget),
        rounds.len() - MIN_EXACT_TAIL_ROUNDS
    );
}

#[test]
fn select_exact_tail_start_one_oversized_newest_round_stays_minimum_tail() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(20)),
        fixture_round(2, &"beta ".repeat(20)),
        fixture_round(3, &"oversized ".repeat(600)),
    ];
    let keep_recent_budget = estimate_round_tokens(rounds.last().unwrap()).saturating_sub(1);

    assert_eq!(
        select_exact_tail_start(&rounds, keep_recent_budget),
        rounds.len() - MIN_EXACT_TAIL_ROUNDS
    );
}

#[test]
fn select_exact_tail_start_huge_old_round_excluded_before_recent_tail() {
    let rounds = vec![
        fixture_round(1, &"huge oldest ".repeat(800)),
        fixture_round(2, &"recent one ".repeat(6)),
        fixture_round(3, &"recent two ".repeat(6)),
        fixture_round(4, &"recent three ".repeat(6)),
    ];
    let keep_recent_budget = estimate_round_tokens(&rounds[1])
        + estimate_round_tokens(&rounds[2])
        + estimate_round_tokens(&rounds[3]);

    assert_eq!(select_exact_tail_start(&rounds, keep_recent_budget), 1);
}

#[test]
fn select_exact_tail_start_respects_single_token_boundary_step() {
    let rounds = vec![
        fixture_round(1, &"older ".repeat(4)),
        fixture_round(2, &"older ".repeat(8)),
        fixture_round(3, &"boundary ".repeat(16)),
        fixture_round(4, &"boundary ".repeat(16)),
        fixture_round(5, &"boundary ".repeat(16)),
    ];
    let boundary_keep_recent_budget = estimate_round_tokens(&rounds[2])
        + estimate_round_tokens(&rounds[3])
        + estimate_round_tokens(&rounds[4]);

    assert_eq!(
        select_exact_tail_start(&rounds, boundary_keep_recent_budget.saturating_sub(1)),
        3
    );
    assert_eq!(
        select_exact_tail_start(&rounds, boundary_keep_recent_budget),
        2
    );
}

#[test]
fn build_turn_local_projection_exact_projection_meets_effective_budget() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(120)),
        fixture_round(2, &"beta ".repeat(160)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut exact_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    for round in &rounds {
        exact_conversation.extend(exact_round_messages(round));
    }
    let exact_estimated_tokens = estimate_projection_tokens(&prompt_frame, &exact_conversation);

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        exact_estimated_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    assert!(projection.compaction.is_none());
    assert!(
        !projection.conversation.iter().any(|message| match message {
            ConversationMessage::UserText(text) => {
                text.contains("progress checkpoint request")
            }
            _ => false,
        })
    );
}

#[test]
fn build_turn_local_projection_minimum_projection_can_hit_exact_budget() {
    let rounds = vec![
        fixture_round_with_follow_up(1, &"alpha ".repeat(240), "continue"),
        fixture_round_with_follow_up(2, &"gamma ".repeat(120), "continue"),
        fixture_round_with_follow_up(3, &"exact ".repeat(80), "continue"),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut minimum_viable_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    minimum_viable_conversation.extend(
        rounds[..2]
            .iter()
            .flat_map(|round| &round.follow_up_user_texts)
            .cloned()
            .map(ConversationMessage::UserText),
    );
    minimum_viable_conversation.extend(exact_round_messages(&rounds[2]));
    let minimum_projection_estimated_tokens =
        estimate_projection_tokens(&prompt_frame, &minimum_viable_conversation);
    let mut exact_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    for round in &rounds {
        exact_conversation.extend(exact_round_messages(round));
    }
    let exact_projection_estimated_tokens =
        estimate_projection_tokens(&prompt_frame, &exact_conversation);
    assert!(
        exact_projection_estimated_tokens > minimum_projection_estimated_tokens + 5,
        "exact projection should exceed minimum test budget"
    );

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        minimum_projection_estimated_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection
        .compaction
        .as_ref()
        .expect("expected compaction stats");
    assert_eq!(compaction.exact_tail_rounds, 1);
    assert_eq!(
        compaction.compacted_rounds + compaction.exact_tail_rounds,
        rounds.len()
    );
    assert_eq!(
        compaction.projected_estimated_tokens,
        minimum_projection_estimated_tokens
    );
    assert_eq!(
        projection
            .conversation
            .iter()
            .filter(|message| matches!(message, ConversationMessage::UserText(text) if text == "continue"))
            .count(),
        3,
        "prefix and exact-tail follow-ups must all remain"
    );
    assert!(compaction.strict_fallback_applied);
}

#[test]
fn build_turn_local_projection_compacts_at_trigger_before_hard_budget() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(240)),
        fixture_round(2, &"beta ".repeat(180)),
        fixture_round(3, &"gamma ".repeat(120)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut exact_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    for round in &rounds {
        exact_conversation.extend(exact_round_messages(round));
    }
    let exact_tokens = estimate_projection_tokens(&prompt_frame, &exact_conversation);
    let hard_budget = exact_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 200;
    let trigger_budget = exact_tokens
        .saturating_sub(80)
        .saturating_add(CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS);

    let projection = build_turn_local_projection_with_runtime_reminder(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-trigger".into()),
        hard_budget,
        trigger_budget,
        100,
        2_500,
        None,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection.compaction.expect("trigger should compact");
    assert_eq!(
        compaction.trigger_reason,
        "estimated_tokens_exceeded_trigger"
    );
    assert!(compaction.pre_compaction_estimated_tokens < hard_budget);
    assert!(
        compaction.projected_estimated_tokens
            <= trigger_budget.saturating_sub(CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS)
    );
    assert!(!compaction.trigger_budget_fallback_applied);
}

#[test]
fn build_turn_local_projection_reports_zero_trigger_budget_fallback() {
    let rounds = vec![
        fixture_round_with_tool(
            1,
            "inspect command",
            "ExecCommand",
            serde_json::json!({"cmd": "printf ok"}),
        ),
        fixture_round_with_tool(
            2,
            "inspect command",
            "ExecCommand",
            serde_json::json!({"cmd": "printf ok"}),
        ),
    ];
    let prompt_frame = fixture_prompt_frame();
    let projection = build_turn_local_projection_with_runtime_reminder(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-trigger-fallback".into()),
        4_000,
        CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS,
        100,
        usize::MAX,
        None,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection.compaction.expect("repeated rounds should fold");
    assert!(compaction.trigger_budget_fallback_applied);
    assert_eq!(
        compaction.effective_budget_estimated_tokens,
        4_000 - CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
    );
}

#[test]
fn build_turn_local_projection_zero_recap_budget_keeps_exact_tail() {
    let rounds = vec![
        fixture_round(1, &"huge ".repeat(400)),
        fixture_round_with_follow_up(2, &"compact ".repeat(4), "continue"),
        fixture_round_with_follow_up(3, &"exact ".repeat(4), "continue"),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut exact_tail_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    exact_tail_conversation.extend(exact_round_messages(&rounds[1]));
    exact_tail_conversation.extend(exact_round_messages(&rounds[2]));
    let exact_tail_projection_tokens =
        estimate_projection_tokens(&prompt_frame, &exact_tail_conversation);

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        exact_tail_projection_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection
        .compaction
        .as_ref()
        .expect("expected compaction stats");
    assert_eq!(compaction.exact_tail_rounds, 2);
    assert_eq!(
        compaction.compacted_rounds + compaction.exact_tail_rounds,
        rounds.len()
    );
    assert!(
        projection.conversation.iter().all(|message| match message {
            ConversationMessage::UserText(text) => !text.contains("Turn-local recap for older"),
            _ => true,
        }),
        "projection should not include an empty recap when recap budget is zero"
    );
}

#[test]
fn build_turn_local_projection_minimum_projection_falls_off_by_one_on_tight_budget() {
    let rounds = vec![
        fixture_round_with_follow_up(1, &"alpha ".repeat(240), "continue"),
        fixture_round_with_follow_up(2, &"beta ".repeat(200), "continue"),
        fixture_round_with_follow_up(3, &"gamma ".repeat(120), "continue"),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut minimum_viable_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    minimum_viable_conversation.extend(exact_round_messages(&rounds[2]));
    let minimum_projection_estimated_tokens =
        estimate_projection_tokens(&prompt_frame, &minimum_viable_conversation);
    let optimal_prompt_budget =
        minimum_projection_estimated_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let tight_projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        optimal_prompt_budget - 1,
        120,
    );

    match tight_projection {
        TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) => {
            assert_eq!(
                diagnostics.reason, "minimum_exact_round_unfit",
                "tight budget should fail minimum projection"
            );
        }
        TurnLocalProjectionOutcome::Projection(_) => {
            panic!("expected baseline over budget at one-token tighter budget");
        }
    }
}

#[test]
fn build_turn_local_projection_tool_overhead_can_flip_baseline_fit_boundary() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(120)),
        fixture_round(2, &"beta ".repeat(80)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let mut exact_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    for round in &rounds {
        exact_conversation.extend(exact_round_messages(round));
    }
    let exact_projection_estimated_tokens =
        estimate_projection_tokens(&prompt_frame, &exact_conversation);
    let prompt_budget =
        exact_projection_estimated_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let projection_without_tools = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        prompt_budget,
        120,
    );

    assert!(matches!(
        projection_without_tools,
        TurnLocalProjectionOutcome::Projection(_)
    ));

    let heavy_tools = vec![
        fixture_tool_spec("tool-a", 2_000),
        fixture_tool_spec("tool-b", 2_000),
        fixture_tool_spec("tool-c", 2_000),
    ];
    let projection_with_tools = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &heavy_tools,
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        prompt_budget,
        120,
    );

    assert!(matches!(
        projection_with_tools,
        TurnLocalProjectionOutcome::BaselineOverBudget(_)
    ));
}

#[test]
fn build_turn_local_projection_tool_overhead_preserves_exact_tail() {
    let rounds = vec![
        fixture_round(1, &"huge ".repeat(360)),
        fixture_round_with_follow_up(2, &"compact ".repeat(12), "continue"),
        fixture_round_with_follow_up(3, &"exact ".repeat(6), "continue"),
    ];
    let prompt_frame = fixture_prompt_frame();
    let heavy_tools = vec![
        fixture_tool_spec("tool-heavy", 1_200),
        fixture_tool_spec("tool-heavy-2", 1_200),
    ];
    let tool_overhead_estimated_tokens = estimate_tool_specs_tokens(&heavy_tools);
    let mut minimum_viable_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    minimum_viable_conversation.extend(
        rounds[..2]
            .iter()
            .flat_map(|round| &round.follow_up_user_texts)
            .cloned()
            .map(ConversationMessage::UserText),
    );
    minimum_viable_conversation.extend(exact_round_messages(&rounds[2]));
    let minimum_projection_estimated_tokens =
        estimate_projection_tokens(&prompt_frame, &minimum_viable_conversation);
    let prompt_budget = minimum_projection_estimated_tokens
        + tool_overhead_estimated_tokens
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &heavy_tools,
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        prompt_budget,
        120,
    );

    let TurnLocalProjectionOutcome::Projection(projection) = projection else {
        panic!("expected projection outcome");
    };
    let compaction = projection
        .compaction
        .as_ref()
        .expect("expected compaction stats");
    assert!(compaction.exact_tail_rounds > 0);
    assert_eq!(
        compaction.compacted_rounds + compaction.exact_tail_rounds,
        rounds.len()
    );
    assert_eq!(
        projection
            .conversation
            .iter()
            .filter(|message| matches!(message, ConversationMessage::UserText(text) if text == "continue"))
            .count(),
        2,
        "prefix and exact-tail follow-ups must all remain"
    );
}

#[test]
fn build_turn_local_projection_checkpoint_overhead_drives_fallback_boundary() {
    let rounds = vec![
        fixture_round(1, &"huge ".repeat(2_000)),
        fixture_round(2, &"compact ".repeat(20)),
        fixture_round(3, &"compact ".repeat(20)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let checkpoint_prompt_tokens =
        estimate_text_tokens(COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT);
    let mut exact_tail_single_round_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    exact_tail_single_round_conversation.extend(exact_round_messages(&rounds[2]));
    let mut exact_tail_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    exact_tail_conversation.extend(exact_round_messages(&rounds[1]));
    exact_tail_conversation.extend(exact_round_messages(&rounds[2]));
    let checkpointed_tail_projection_tokens =
        estimate_projection_tokens(&prompt_frame, &exact_tail_conversation)
            + checkpoint_prompt_tokens;
    let minimum_projection_tokens =
        estimate_projection_tokens(&prompt_frame, &exact_tail_single_round_conversation);
    let minimum_prompt_budget =
        minimum_projection_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;
    let tight_prompt_budget =
        checkpointed_tail_projection_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS - 1;
    let relaxed_prompt_budget =
        checkpointed_tail_projection_tokens + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    assert!(minimum_prompt_budget < tight_prompt_budget);
    assert!(relaxed_prompt_budget > tight_prompt_budget);

    let minimum_projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-min".into()),
        minimum_prompt_budget,
        120,
    );
    let TurnLocalProjectionOutcome::Projection(minimum_projection) = minimum_projection else {
        panic!("expected minimum baseline projection");
    };
    assert!(minimum_projection.compaction.is_some());
    assert!(
        minimum_projection
            .compaction
            .as_ref()
            .expect("minimum compaction")
            .strict_fallback_applied
    );

    let strict_projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        tight_prompt_budget,
        120,
    );
    let TurnLocalProjectionOutcome::Projection(strict_projection) = strict_projection else {
        panic!("expected projection outcome");
    };
    let strict_compaction = strict_projection
        .compaction
        .as_ref()
        .expect("strict projection compaction");
    assert_eq!(
        strict_projection
            .compaction
            .as_ref()
            .expect("compaction stats")
            .exact_tail_rounds,
        1
    );
    assert!(strict_compaction.strict_fallback_applied);

    let relaxed_projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-2".into()),
        relaxed_prompt_budget,
        120,
    );
    let TurnLocalProjectionOutcome::Projection(relaxed_projection) = relaxed_projection else {
        panic!("expected projection outcome");
    };
    let relaxed_compaction = relaxed_projection
        .compaction
        .as_ref()
        .expect("compaction stats");
    assert!(!relaxed_compaction.strict_fallback_applied);
    assert!(relaxed_compaction.exact_tail_rounds >= strict_compaction.exact_tail_rounds);
}

#[test]
fn build_turn_local_projection_checkpoint_mode_overhead_boundary() {
    let rounds = vec![
        fixture_round(1, &"alpha ".repeat(140)),
        fixture_round(2, &"beta ".repeat(140)),
        fixture_round(3, &"gamma ".repeat(140)),
        fixture_round(4, &"delta ".repeat(140)),
    ];
    let prompt_frame = fixture_prompt_frame();
    let full_state = TurnLocalCheckpointAnchor::default();
    let delta_state = checkpoint_state_with_latest("checkpoint baseline", 2, 0);

    let baseline_budget = 1_200;
    let full_projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &full_state,
        Some("req-full".into()),
        baseline_budget,
        120,
    );
    let delta_projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &delta_state,
        Some("req-delta".into()),
        baseline_budget,
        120,
    );

    match full_projection {
        TurnLocalProjectionOutcome::Projection(full) => {
            if let Some(full_compaction) = full.compaction.as_ref() {
                assert_eq!(
                    full_compaction.compacted_rounds + full_compaction.exact_tail_rounds,
                    rounds.len()
                );
                assert!(!full_compaction.strict_fallback_applied);
                assert_eq!(
                    full_compaction.checkpoint_mode,
                    Some(TurnLocalCheckpointMode::Full)
                );
                assert_eq!(
                    full_compaction.checkpoint_request_id.as_deref(),
                    Some("req-full")
                );
            }
        }
        TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) => {
            assert!(
                diagnostics.minimum_projection_estimated_tokens
                    > diagnostics.effective_budget_estimated_tokens,
                "expected full checkpoint mode to fail because minimum projection does not fit"
            );
        }
    }

    let TurnLocalProjectionOutcome::Projection(delta) = delta_projection else {
        panic!("expected projection under existing delta checkpoint state");
    };
    if let Some(delta_compaction) = delta.compaction.as_ref() {
        assert_eq!(
            delta_compaction.compacted_rounds + delta_compaction.exact_tail_rounds,
            rounds.len()
        );
        assert!(!delta_compaction.strict_fallback_applied);
        assert_eq!(
            delta_compaction.checkpoint_mode,
            Some(TurnLocalCheckpointMode::Delta)
        );
        assert_eq!(
            delta_compaction.checkpoint_request_id.as_deref(),
            Some("req-delta")
        );
    }
}

#[test]
fn build_turn_local_projection_reports_baseline_over_budget_when_min_tail_still_exceeds_budget() {
    let rounds = vec![fixture_round(1, &"alpha ".repeat(300))];
    let prompt_frame = fixture_prompt_frame();
    let exact_projection = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )]
    .into_iter()
    .chain(exact_round_messages(&rounds[0]))
    .collect::<Vec<_>>();
    let exact_estimated_tokens = estimate_projection_tokens(&prompt_frame, &exact_projection);

    let projection = build_turn_local_projection(
        &prompt_frame,
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("req-1".into()),
        320,
        120,
    );

    match projection {
        TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) => {
            assert!(
                diagnostics.reason == "minimum_exact_round_unfit"
                    || diagnostics.reason == "baseline_unfit"
            );
            assert!(diagnostics.minimum_projection_estimated_tokens > exact_estimated_tokens / 2);
            assert!(
                diagnostics.minimum_projection_estimated_tokens
                    > diagnostics.effective_budget_estimated_tokens
            );
        }
        TurnLocalProjectionOutcome::Projection(_) => {
            panic!("expected baseline-over-budget outcome");
        }
    }
}

#[test]
fn build_turn_local_projection_degraded_last_round_still_fails_on_extreme_budget() {
    // When even the degraded version cannot fit, should still report minimum_exact_round_unfit.
    let rounds = vec![fixture_round(1, &"huge content ".repeat(500))];
    let prompt_frame = fixture_prompt_frame();

    // Very tight budget: just barely above baseline, but far below even a minimal degraded round.
    let baseline_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    let baseline_tokens = estimate_projection_tokens(&prompt_frame, &baseline_conversation);
    let prompt_budget = baseline_tokens + 10 + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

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
        TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) => {
            assert!(
                diagnostics.reason == "minimum_exact_round_unfit"
                    || diagnostics.reason == "baseline_unfit",
                "expected minimum_exact_round_unfit or baseline_unfit, got: {}",
                diagnostics.reason
            );
        }
        TurnLocalProjectionOutcome::Projection(_) => {
            panic!("expected BaselineOverBudget on extreme budget, got Projection");
        }
    }
}

#[test]
fn estimate_text_tokens_ascii() {
    assert_eq!(estimate_text_tokens(""), 0);
    assert_eq!(estimate_text_tokens("a"), 1);
    assert_eq!(estimate_text_tokens("abcd"), 1);
    assert_eq!(estimate_text_tokens("abcde"), 2);
    assert_eq!(estimate_text_tokens(&"x".repeat(100)), 25);
}

#[test]
fn estimate_text_tokens_multibyte() {
    let chinese = "你好世界";
    assert_eq!(estimate_text_tokens(chinese), 1);

    let japanese = "こんにちは世界テスト";
    assert_eq!(estimate_text_tokens(japanese), 3);
}

#[test]
fn projection_image_reserve_is_independent_of_base64_length() {
    let image = |bytes| ConversationMessage::UserImage {
        prompt: "look".into(),
        media_type: "image/png".into(),
        data_base64: "x".repeat(bytes).into(),
        optional_history: false,
    };
    let frame = prompt_frame();
    let small = estimate_projection_tokens(&frame, &[image(4)]);
    assert_eq!(small, estimate_projection_tokens(&frame, &[image(100_000)]));
    assert_eq!(
        small,
        estimate_prompt_frame_tokens(&frame)
            + estimate_text_tokens("look")
            + estimate_image_tokens("xxxx")
    );
    assert_eq!(
        estimate_projection_tokens(&frame, &[image(4), image(4)]),
        small + estimate_text_tokens("look") + estimate_image_tokens("xxxx")
    );
}

#[test]
fn projection_uses_image_dimensions_when_available() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use image::{DynamicImage, ImageFormat};
    use std::io::Cursor;

    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(200, 200)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    let data_base64 = STANDARD.encode(bytes.into_inner());
    let image_tokens = estimate_image_tokens(&data_base64);
    assert_eq!(image_tokens, 64);
    let frame = prompt_frame();
    let image = ConversationMessage::UserImage {
        prompt: "look".into(),
        media_type: "image/png".into(),
        data_base64: data_base64.into(),
        optional_history: true,
    };
    assert_eq!(
        estimate_projection_tokens(&frame, &[image]),
        estimate_prompt_frame_tokens(&frame) + estimate_text_tokens("look") + image_tokens
    );
}

#[test]
fn strict_minimum_projection_keeps_prefix_followups_with_tight_trigger_budget() {
    let follow_up = "prefix evidence".repeat(140);
    let rounds = [
        round(&"old assistant".repeat(2000), &[&follow_up]),
        round("tail", &[]),
    ];
    let request_budget = 1400;
    let outcome = build_turn_local_projection_with_runtime_reminder(
        &prompt_frame(),
        &rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        None,
        request_budget,
        600,
        1,
        usize::MAX,
        None,
    );
    let TurnLocalProjectionOutcome::Projection(projection) = outcome else {
        panic!("minimum full evidence fits the hard request budget");
    };
    user_text_position(&projection.conversation, &follow_up);
    let stats = projection.compaction.as_ref().unwrap();
    assert_eq!(stats.compacted_rounds, 1);
    assert!(stats.checkpoint_mode.is_none());
    assert!(
        stats.projected_estimated_tokens
            <= request_budget - CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
    );
}
