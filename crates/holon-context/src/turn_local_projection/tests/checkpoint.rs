use super::*;

#[test]
fn inference_time_is_final_after_compaction() {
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
fn multi_round_compaction_drops_runtime_controls_while_preserving_real_follow_ups() {
    let operator_interjection = "[Operator message received while this turn was in progress]\nPlease verify edge case B before finishing.";
    let runtime_max_output_prompt =
        "Output token limit hit. Continue exactly where you left off. Do not restart.";
    let runtime_wait_prompt =
        "The previous WaitFor final report request failed with a recoverable tool error.";

    let mut first_round = fixture_round(1, &"early investigation ".repeat(220));
    first_round.runtime_control_texts = vec![runtime_wait_prompt.to_string()];
    first_round.estimated_tokens = build_round_estimated_tokens_with_controls(
        &first_round.assistant_blocks,
        &first_round.tool_results,
        &first_round.follow_up_user_texts,
        &first_round.runtime_control_texts,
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
    let rounds = vec![first_round, mixed_round, tail_round_3, tail_round_4];

    let prompt_frame = fixture_prompt_frame();
    let tail_tokens = estimate_round_tokens(&rounds[2]) + estimate_round_tokens(&rounds[3]);
    let budget = estimate_prompt_frame_tokens(&prompt_frame)
        + estimate_prompt_blocks_tokens(&prompt_frame.context_blocks)
        + tail_tokens
        + estimate_text_tokens(operator_interjection)
        + 180
        + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS;

    let TurnLocalProjectionOutcome::Projection(projection) =
        build_turn_local_projection(&prompt_frame, &rounds, &[], budget, tail_tokens + 10)
    else {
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
            .any(|text| text.contains(runtime_wait_prompt)),
        "runtime control prompts must never leak into preserved_follow_ups: {all_user_texts:?}"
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
    let TurnLocalProjectionOutcome::Projection(strict) =
        build_turn_local_projection(&prompt_frame, &rounds, &[], min_budget, 64)
    else {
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
            .any(|text| text.contains(runtime_wait_prompt)
                || text.contains(runtime_max_output_prompt)),
        "strict fallback must not retain runtime control prompts: {strict_user_texts:?}"
    );
}
