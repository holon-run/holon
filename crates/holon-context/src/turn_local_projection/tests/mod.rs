use super::*;
use crate::checkpoint_prompts::COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT;

mod budget;
mod checkpoint;
mod messages;
mod recovery_constraints;

fn project_with_inference_time(
    rounds: &[TurnRoundRecord],
    budget: usize,
    time: &str,
) -> TurnLocalProjectionOutcome {
    build_turn_local_projection_with_time(
        &fixture_prompt_frame(),
        rounds,
        &[],
        &TurnLocalCheckpointAnchor::default(),
        Some("time-test".into()),
        budget,
        budget,
        120,
        usize::MAX,
        None,
        Some(time),
    )
}

fn is_inference_time_message(message: &ConversationMessage, time: &str) -> bool {
    matches!(message, ConversationMessage::UserBlocks(blocks)
        if blocks.len() == 1
            && blocks[0].text == time
            && blocks[0].stability == crate::PromptStability::TurnScoped
            && !blocks[0].cache_breakpoint)
}

fn fixture_round(round: usize, text: &str) -> TurnRoundRecord {
    let assistant_blocks = vec![ModelBlock::Text {
        text: text.to_string(),
    }];
    let text_blocks = vec![text.to_string()];
    let tool_results = Vec::new();
    TurnRoundRecord {
        inference_time: None,
        round,
        estimated_tokens: build_round_estimated_tokens(&assistant_blocks, &tool_results, &[]),
        assistant_blocks,
        text_blocks,
        tool_calls: Vec::new(),
        tool_results,
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts: Vec::new(),
        runtime_control_texts: Vec::new(),
    }
}

fn fixture_round_with_follow_up(round: usize, text: &str, follow_up: &str) -> TurnRoundRecord {
    let assistant_blocks = vec![ModelBlock::Text {
        text: text.to_string(),
    }];
    let text_blocks = vec![text.to_string()];
    let follow_up_user_texts = vec![follow_up.to_string()];
    let tool_results = Vec::new();
    TurnRoundRecord {
        inference_time: None,
        round,
        estimated_tokens: build_round_estimated_tokens(
            &assistant_blocks,
            &tool_results,
            &follow_up_user_texts,
        ),
        assistant_blocks,
        text_blocks,
        tool_calls: Vec::new(),
        tool_results,
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts,
        runtime_control_texts: Vec::new(),
    }
}

fn fixture_round_with_tool(
    round: usize,
    text: &str,
    tool_name: &str,
    input: Value,
) -> TurnRoundRecord {
    let call = ToolCall {
        id: format!("call_{round}"),
        name: tool_name.to_string(),
        input: input.clone(),
    };
    let assistant_blocks = vec![
        ModelBlock::Text {
            text: text.to_string(),
        },
        ModelBlock::ToolUse {
            id: call.id.clone(),
            name: call.name.clone(),
            input,
            kind: holon_provider::provider::ModelToolCallKind::Function,
            provider_data: None,
        },
    ];
    let text_blocks = vec![text.to_string()];
    let tool_results = Vec::new();
    TurnRoundRecord {
        inference_time: None,
        round,
        estimated_tokens: build_round_estimated_tokens(&assistant_blocks, &tool_results, &[]),
        assistant_blocks,
        text_blocks,
        tool_calls: vec![call],
        tool_results,
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts: Vec::new(),
        runtime_control_texts: Vec::new(),
    }
}

fn fixture_tool_only_round_with_result(round: usize, follow_up: &str) -> TurnRoundRecord {
    let call = ToolCall {
        id: format!("call_{round}"),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({ "cmd": "printf ok" }),
    };
    let assistant_blocks = vec![ModelBlock::ToolUse {
        id: call.id.clone(),
        name: call.name.clone(),
        input: call.input.clone(),
        kind: holon_provider::provider::ModelToolCallKind::Function,
        provider_data: None,
    }];
    let tool_results = vec![ToolResultBlock {
        tool_use_id: call.id.clone(),
        content: "ok".to_string(),
        is_error: false,
        error: None,
    }];
    let follow_up_user_texts = vec![follow_up.to_string()];
    TurnRoundRecord {
        inference_time: None,
        round,
        estimated_tokens: build_round_estimated_tokens(
            &assistant_blocks,
            &tool_results,
            &follow_up_user_texts,
        ),
        assistant_blocks,
        text_blocks: Vec::new(),
        tool_calls: vec![call],
        tool_results,
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts,
        runtime_control_texts: Vec::new(),
    }
}

fn fixture_round_with_tool_result(
    round: usize,
    text: &str,
    tool_name: &str,
    input: Value,
    status: ToolResultStatus,
) -> TurnRoundRecord {
    let mut record = fixture_round_with_tool(round, text, tool_name, input);
    record.tool_result_envelopes = vec![ToolResultEnvelope {
        tool_name: tool_name.to_string(),
        status,
        summary_text: None,
        input_coercion: None,
        result: None,
        error: None,
    }];
    record
}

fn checkpoint_state_with_latest(
    text: &str,
    response_round: usize,
    anchor_generation: u64,
) -> TurnLocalCheckpointAnchor<'_> {
    TurnLocalCheckpointAnchor {
        latest: Some(TurnLocalCheckpointSnapshot {
            response_round: Some(response_round),
            source_turn_index: None,
            text,
            anchor_generation,
        }),
        anchor_generation,
    }
}

fn fixture_prompt_frame() -> ProviderPromptFrame {
    ProviderPromptFrame::structured(
        "system",
        vec![PromptContentBlock {
            text: "system".to_string(),
            stability: crate::PromptStability::Stable,
            cache_breakpoint: false,
        }],
        vec![PromptContentBlock {
            text: "context".to_string(),
            stability: crate::PromptStability::AgentScoped,
            cache_breakpoint: true,
        }],
        None,
    )
}

fn fixture_tool_spec(name: &str, payload_size: usize) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: format!("fixture tool {name}"),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "payload": "x".repeat(payload_size),
            },
        }),
        freeform_grammar: None,
    }
}

fn fixture_round_with_large_tool_result(
    round: usize,
    assistant_text: &str,
    tool_result_content: &str,
) -> TurnRoundRecord {
    let call = ToolCall {
        id: format!("call_{round}"),
        name: "ExecCommand".to_string(),
        input: serde_json::json!({ "cmd": "echo hello" }),
    };
    let assistant_blocks = vec![
        ModelBlock::Text {
            text: assistant_text.to_string(),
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
        content: tool_result_content.to_string(),
        is_error: false,
        error: None,
    }];
    let follow_up_user_texts = vec!["continue".to_string()];
    TurnRoundRecord {
        inference_time: None,
        round,
        estimated_tokens: build_round_estimated_tokens(
            &assistant_blocks,
            &tool_results,
            &follow_up_user_texts,
        ),
        assistant_blocks,
        text_blocks: vec![assistant_text.to_string()],
        tool_calls: vec![call],
        tool_results,
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts,
        runtime_control_texts: Vec::new(),
    }
}

fn round(text: &str, follow_ups: &[&str]) -> TurnRoundRecord {
    let assistant_blocks = vec![ModelBlock::Text { text: text.into() }];
    let follow_up_user_texts: Vec<String> = follow_ups.iter().map(|text| (*text).into()).collect();
    TurnRoundRecord {
        inference_time: None,
        round: 1,
        estimated_tokens: build_round_estimated_tokens(
            &assistant_blocks,
            &[],
            &follow_up_user_texts,
        ),
        assistant_blocks,
        text_blocks: vec![text.into()],
        tool_calls: Vec::new(),
        tool_results: Vec::new(),
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts,
        runtime_control_texts: Vec::new(),
    }
}

fn tool_round(id: &str, follow_ups: &[&str]) -> TurnRoundRecord {
    let mut round = round("", follow_ups);
    round.assistant_blocks = vec![ModelBlock::ToolUse {
        id: id.into(),
        name: "ExecCommand".into(),
        input: serde_json::json!({"cmd": "printf ok"}),
        kind: holon_provider::provider::ModelToolCallKind::Function,
        provider_data: None,
    }];
    round.tool_results = vec![ToolResultBlock {
        tool_use_id: id.into(),
        content: "ok".into(),
        is_error: false,
        error: None,
    }];
    round.estimated_tokens = build_round_estimated_tokens(
        &round.assistant_blocks,
        &round.tool_results,
        &round.follow_up_user_texts,
    );
    round
}

fn prompt_frame() -> ProviderPromptFrame {
    ProviderPromptFrame::structured("system", Vec::new(), Vec::new(), None)
}

fn user_text_position(conversation: &[ConversationMessage], expected: &str) -> usize {
    let positions: Vec<_> = conversation
        .iter()
        .enumerate()
        .filter_map(|(index, message)| match message {
            ConversationMessage::UserText(text) if text == expected => Some(index),
            _ => None,
        })
        .collect();
    assert_eq!(
        positions.len(),
        1,
        "full follow-up must appear exactly once"
    );
    positions[0]
}
