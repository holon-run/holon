use anyhow::{Context, Result};
use holon::{
    config::{AppConfig, ProviderId},
    provider::{
        AgentProvider, AnthropicProvider, ConversationMessage, ModelBlock, ProviderPromptFrame,
        ProviderTurnRequest, ToolResultBlock,
    },
    tool::ToolSpec,
};
use serde_json::json;

#[tokio::test]
#[ignore = "requires an isolated HOLON_HOME and a running official llama-server with a tool-capable template"]
async fn live_llamacpp_text_and_tool_round_trip() -> Result<()> {
    let alias = std::env::var("HOLON_LLAMACPP_TEST_MODEL").context("set the test model alias")?;
    let config = AppConfig::load_for_config_inspection()?;
    let runtime = &config.providers[&ProviderId::parse("llamacpp")?];
    let provider =
        AnthropicProvider::from_runtime_config(runtime, &alias, 128, &config.home_dir, true)?;
    let request = |system: &str, conversation, tools| ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame::plain(system),
        conversation,
        tools,
        native_web_search: None,
        response_format: None,
    };
    let text = provider
        .complete_turn(request(
            "Follow the user instruction exactly.",
            vec![ConversationMessage::UserText(
                "Reply with only HELLO.".into(),
            )],
            vec![],
        ))
        .await
        .context("ordinary Messages text request")?;
    let text_output = text_from(&text.blocks);
    assert!(text_output.contains("HELLO"), "{text_output:?}");
    println!("text={text_output:?}");

    let tool = ToolSpec {
        name: "lookup_code".into(),
        description: "Retrieve the code for the requested color.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {"color": {"type": "string"}},
            "required": ["color"]
        }),
        freeform_grammar: None,
    };
    let system = "You have tools. Use the supplied tool instead of writing a textual answer.";
    let mut conversation = vec![ConversationMessage::UserText(
        "Use lookup_code with color blue. What is the code?".into(),
    )];
    let first = provider
        .complete_turn(request(system, conversation.clone(), vec![tool.clone()]))
        .await
        .context("Messages request offering lookup_code")?;
    let (id, input) = first
        .blocks
        .iter()
        .find_map(|block| match block {
            ModelBlock::ToolUse {
                id, name, input, ..
            } if name == "lookup_code" => Some((id.clone(), input.clone())),
            _ => None,
        })
        .with_context(|| format!("no lookup_code call: {:?}", first.blocks))?;
    assert_eq!(input, json!({"color": "blue"}));
    println!("tool_use id={id} input={input}");
    conversation.push(ConversationMessage::AssistantBlocks(first.blocks));
    conversation.push(ConversationMessage::UserToolResults(vec![
        ToolResultBlock {
            tool_use_id: id,
            content: "42429".into(),
            is_error: false,
            error: None,
        },
    ]));
    let final_response = provider
        .complete_turn(request(system, conversation, vec![tool]))
        .await
        .context("Messages request returning lookup_code result")?;
    let final_text = text_from(&final_response.blocks);
    assert!(final_text.contains("42429"), "{:?}", final_response.blocks);
    println!("after_tool={final_text:?}");
    Ok(())
}

fn text_from(blocks: &[ModelBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ModelBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}
