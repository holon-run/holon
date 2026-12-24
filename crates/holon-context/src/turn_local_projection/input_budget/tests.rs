use super::*;

#[test]
fn uses_actual_input_plus_signed_content_delta_without_relaxing_floor() {
    let previous = ProjectionInputEstimate {
        original_tokens: 7000,
        text_tokens: 6600,
    };
    let current = ProjectionInputEstimate {
        original_tokens: 7000 + 600 - 100,
        text_tokens: 7100,
    };
    assert_eq!(
        current
            .estimate(Some(TurnInputCalibration::new(previous, 8000)))
            .0,
        8500
    );
    assert_eq!(
        current
            .estimate(Some(TurnInputCalibration::new(previous, 6000)))
            .0,
        7500
    );
}

#[test]
fn rounds_up_the_text_margin_without_inflating_structure() {
    let input = ProjectionInputEstimate {
        original_tokens: 301,
        text_tokens: 101,
    };
    assert_eq!(input.estimate(None), (332, "unknown_tokenizer_text_margin"));
}

#[test]
fn uncalibrated_margin_covers_tool_definitions_and_tool_calls_without_inflating_images() {
    use holon_domain::ToolSpec;
    use holon_provider::provider::{
        ModelBlock, ModelToolCallKind, ProviderImageData, ToolResultBlock,
    };
    use serde_json::json;

    let frame = ProviderPromptFrame::plain("You are a careful assistant.");
    let tools = vec![ToolSpec {
        name: "ExecCommand".into(),
        description: "Run a shell command in the workspace and capture bounded output.".repeat(20),
        input_schema: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Shell command to execute."},
                "cwd": {"type": "string", "description": "Optional working directory."}
            },
            "required": ["command"]
        }),
        freeform_grammar: None,
    }];
    let conversation = vec![
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "call_1".into(),
            name: "ExecCommand".into(),
            input: json!({"command": "cargo test --workspace ".repeat(40)}),
            kind: ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "call_1".into(),
            content: "ok: 12 tests passed".into(),
            is_error: false,
            error: None,
        }]),
    ];

    let text_and_tools = ProjectionInputEstimate::new(&frame, &conversation, &tools);
    assert_eq!(
        text_and_tools.text_tokens, text_and_tools.original_tokens,
        "all non-image content including tools and tool calls must be covered by text_tokens"
    );
    let (conservative, source) = text_and_tools.estimate(None);
    assert_eq!(source, "unknown_tokenizer_text_margin");
    assert_eq!(
        conservative,
        text_and_tools.original_tokens.saturating_add(
            text_and_tools
                .original_tokens
                .saturating_mul(3)
                .div_ceil(10)
        )
    );

    // Inline image reserves remain excluded from the text tokenizer margin.
    let mut with_image = conversation;
    with_image.push(ConversationMessage::UserImage {
        prompt: "Inspect screenshot".into(),
        media_type: "image/png".into(),
        data_base64: ProviderImageData::from("AA==".to_string()),
        optional_history: false,
    });
    let mixed = ProjectionInputEstimate::new(&frame, &with_image, &tools);
    let image_reserve = estimate_image_tokens("AA==");
    assert_eq!(
        mixed.original_tokens.saturating_sub(mixed.text_tokens),
        image_reserve
    );
}
