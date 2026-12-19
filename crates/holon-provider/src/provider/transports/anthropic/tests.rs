use super::*;
use crate::provider::{
    PromptContentBlock, ProviderNativeWebSearchKind, ProviderNativeWebSearchRequest,
    ProviderPromptFrame, ToolResultBlock,
};
use holon_domain::PromptStability;
use serde_json::json;

#[test]
fn ensure_placeholder_user_text_cases() {
    let user = |content: serde_json::Value| ApiMessage {
        role: "user",
        content,
    };
    let assistant = |content: serde_json::Value| ApiMessage {
        role: "assistant",
        content,
    };

    for (case, mut messages, expected) in [
        (
            "appends_to_tool_only_user_turn",
            vec![user(
                json!([{ "type": "tool_result", "tool_use_id": "toolu_1" }]),
            )],
            vec![user(json!([
                { "type": "tool_result", "tool_use_id": "toolu_1" },
                { "type": "text", "text": "(continue)" },
            ]))],
        ),
        (
            "checks_latest_user_turn",
            vec![
                user(json!([{ "type": "text", "text": "original query" }])),
                assistant(json!([{ "type": "tool_use", "id": "toolu_1" }])),
                user(json!([{ "type": "tool_result", "tool_use_id": "toolu_1" }])),
            ],
            vec![
                user(json!([{ "type": "text", "text": "original query" }])),
                assistant(json!([{ "type": "tool_use", "id": "toolu_1" }])),
                user(json!([
                    { "type": "tool_result", "tool_use_id": "toolu_1" },
                    { "type": "text", "text": "(continue)" },
                ])),
            ],
        ),
        (
            "fills_empty_latest_user_turn",
            vec![user(json!("original query")), user(json!([]))],
            vec![
                user(json!("original query")),
                user(json!([{ "type": "text", "text": "(continue)" }])),
            ],
        ),
        (
            "fills_whitespace_latest_user_turn",
            vec![
                user(json!("original query")),
                user(json!([{ "type": "text", "text": " \n" }])),
            ],
            vec![
                user(json!("original query")),
                user(json!([
                    { "type": "text", "text": " \n" },
                    { "type": "text", "text": "(continue)" },
                ])),
            ],
        ),
        (
            "preserves_string_latest_user_text",
            vec![user(json!("latest query"))],
            vec![user(json!("latest query"))],
        ),
        (
            "preserves_mixed_latest_user_blocks",
            vec![user(json!([
                { "type": "tool_result", "tool_use_id": "toolu_1" },
                { "type": "text", "text": "latest query" },
            ]))],
            vec![user(json!([
                { "type": "tool_result", "tool_use_id": "toolu_1" },
                { "type": "text", "text": "latest query" },
            ]))],
        ),
        (
            "pushes_user_message_when_no_user_turn",
            vec![assistant(json!([{ "type": "text", "text": "working" }]))],
            vec![
                assistant(json!([{ "type": "text", "text": "working" }])),
                user(json!([{ "type": "text", "text": "(continue)" }])),
            ],
        ),
    ] {
        ensure_placeholder_user_text(&mut messages);
        // A second pass must stay idempotent after a placeholder was added.
        ensure_placeholder_user_text(&mut messages);
        let actual = messages
            .into_iter()
            .map(|message| (message.role, message.content))
            .collect::<Vec<_>>();
        let expected = expected
            .into_iter()
            .map(|message| (message.role, message.content))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "case={case}");
    }
}

#[test]
fn build_anthropic_messages_marks_rolling_cache_tail_cases() {
    let tool_use = || ModelBlock::ToolUse {
        id: "toolu_1".to_string(),
        name: "ExecCommand".to_string(),
        input: json!({ "cmd": "printf ok" }),
        kind: crate::provider::ModelToolCallKind::Function,
        provider_data: None,
    };
    let tool_results = || {
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "toolu_1".to_string(),
            content: "ok".to_string(),
            is_error: false,
            error: None,
        }])
    };

    for (case, conversation, strategy, marker_index, unmarked_index) in [
        (
            "latest_tool_result_messages_native",
            vec![
                ConversationMessage::UserText("inspect".to_string()),
                ConversationMessage::AssistantBlocks(vec![tool_use()]),
                tool_results(),
            ],
            AnthropicCacheStrategy::MessagesNative,
            2,
            1,
        ),
        (
            "latest_tool_result_claude_code_prompt_cache",
            vec![
                ConversationMessage::AssistantBlocks(vec![tool_use()]),
                tool_results(),
            ],
            AnthropicCacheStrategy::ClaudeCodePromptCache,
            1,
            0,
        ),
        (
            "latest_assistant_text_block",
            vec![
                ConversationMessage::UserText("hello".to_string()),
                ConversationMessage::AssistantBlocks(vec![ModelBlock::Text {
                    text: "done".to_string(),
                }]),
            ],
            AnthropicCacheStrategy::MessagesNative,
            1,
            0,
        ),
    ] {
        let messages = build_anthropic_messages(
            &conversation,
            rolling_conversation_cache_marker(&conversation, strategy, true),
            true,
        );
        assert_eq!(
            messages[marker_index].content[0]["cache_control"],
            json!({ "type": "ephemeral" }),
            "case={case}"
        );
        assert!(
            messages[unmarked_index].content[0]
                .get("cache_control")
                .is_none(),
            "case={case}"
        );
    }
}

#[test]
fn rolling_marker_diagnostics_reports_tail_distance() {
    let conversation = vec![
        ConversationMessage::UserText("inspect".to_string()),
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "toolu_1".to_string(),
            name: "ExecCommand".to_string(),
            input: json!({ "cmd": "printf ok" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "toolu_1".to_string(),
            content: "ok".to_string(),
            is_error: false,
            error: None,
        }]),
    ];

    assert_eq!(
        rolling_marker_diagnostics(&conversation, Some((0, 0))),
        (2, false)
    );
    assert_eq!(
        rolling_marker_diagnostics(&conversation, Some((2, 0))),
        (0, true)
    );
    assert_eq!(
        rolling_marker_diagnostics(&conversation, None),
        (conversation.len(), false)
    );
}

#[test]
fn claude_code_prompt_cache_keeps_turn_scoped_context_out_of_system_prefix() {
    let request = ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame {
            system_prompt: "unused plain system".to_string(),
            system_blocks: vec![
                PromptContentBlock {
                    text: "stable system".to_string(),
                    stability: PromptStability::Stable,
                    cache_breakpoint: true,
                },
                PromptContentBlock {
                    text: "turn system".to_string(),
                    stability: PromptStability::TurnScoped,
                    cache_breakpoint: false,
                },
            ],
            context_blocks: vec![
                PromptContentBlock {
                    text: "agent context".to_string(),
                    stability: PromptStability::AgentScoped,
                    cache_breakpoint: true,
                },
                PromptContentBlock {
                    text: "current turn".to_string(),
                    stability: PromptStability::TurnScoped,
                    cache_breakpoint: false,
                },
            ],
            cache: None,
        },
        conversation: vec![ConversationMessage::UserBlocks(vec![
            PromptContentBlock {
                text: "agent context".to_string(),
                stability: PromptStability::AgentScoped,
                cache_breakpoint: true,
            },
            PromptContentBlock {
                text: "current turn".to_string(),
                stability: PromptStability::TurnScoped,
                cache_breakpoint: false,
            },
        ])],
        tools: vec![],
        native_web_search: None,
        response_format: None,
    };

    let system = build_anthropic_system(
        &request,
        AnthropicCacheStrategy::ClaudeCodePromptCache,
        true,
    );
    let system_text = system
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(system_text.contains("stable system"));
    assert!(system_text.contains("agent context"));
    assert!(!system_text.contains("current turn"));
    assert_eq!(
        system
            .as_array()
            .unwrap()
            .iter()
            .find(|block| block.get("text").and_then(Value::as_str) == Some("turn system"))
            .and_then(|block| block.get("cache_control")),
        None
    );

    // The materialized context head is stripped entirely; TurnScoped
    // context is re-attached at the message tail instead of the head.
    let conversation = strip_initial_context_message(&request);
    assert!(matches!(
        conversation.as_slice(),
        [ConversationMessage::UserText(text)] if text == "Continue using the context above."
    ));
    assert_eq!(
        turn_scoped_context_blocks(&request)
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>(),
        vec!["current turn"]
    );
}

fn turn_scoped_tail_request() -> ProviderTurnRequest {
    let context_blocks = vec![
        PromptContentBlock {
            text: "agent context".to_string(),
            stability: PromptStability::AgentScoped,
            cache_breakpoint: true,
        },
        PromptContentBlock {
            text: "current turn".to_string(),
            stability: PromptStability::TurnScoped,
            cache_breakpoint: false,
        },
    ];
    ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame::structured(
            "stable system".to_string(),
            vec![PromptContentBlock {
                text: "stable system".to_string(),
                stability: PromptStability::Stable,
                cache_breakpoint: true,
            }],
            context_blocks.clone(),
            None,
        ),
        conversation: vec![
            ConversationMessage::UserBlocks(context_blocks),
            ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
                id: "toolu_1".to_string(),
                name: "ExecCommand".to_string(),
                input: json!({ "cmd": "printf ok" }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }]),
            ConversationMessage::UserToolResults(vec![ToolResultBlock {
                tool_use_id: "toolu_1".to_string(),
                content: "ok".to_string(),
                is_error: false,
                error: None,
            }]),
        ],
        tools: vec![],
        native_web_search: None,
        response_format: None,
    }
}

#[test]
fn shared_system_boundary_survives_both_cache_strategies_and_context_layouts() {
    let shared = "## identity\nfixed role\n\n## tool_contract\nfixed tools\n\n";
    for strategy in [
        AnthropicCacheStrategy::MessagesNative,
        AnthropicCacheStrategy::ClaudeCodePromptCache,
    ] {
        for enabled in [false, true] {
            for materialized in [false, true] {
                for agent in ["agent-a", "agent-b"] {
                    let mut request = turn_scoped_tail_request();
                    let suffix = format!("## workspace\n/{agent}/task");
                    request.prompt_frame.system_prompt = format!("{shared}{suffix}");
                    request.prompt_frame.system_blocks = vec![
                        PromptContentBlock {
                            text: shared.into(),
                            stability: PromptStability::Stable,
                            cache_breakpoint: true,
                        },
                        PromptContentBlock {
                            text: suffix.clone(),
                            stability: PromptStability::Stable,
                            cache_breakpoint: false,
                        },
                    ];
                    if !materialized {
                        request.conversation.remove(0);
                    }
                    let system = build_anthropic_system(&request, strategy, enabled);
                    let system_blocks = system.as_array().unwrap();
                    let offset = usize::from(
                        enabled && strategy == AnthropicCacheStrategy::ClaudeCodePromptCache,
                    );
                    assert_eq!(system_blocks[offset]["text"], shared);
                    assert_eq!(system_blocks[offset + 1]["text"], suffix);
                    assert_eq!(
                        system_blocks[offset].get("cache_control").is_some(),
                        enabled,
                    );
                    assert!(system_blocks[offset + 1].get("cache_control").is_none());
                    // No instance-dependent text precedes the shared content.
                    if offset == 1 {
                        assert_eq!(
                            system_blocks[0]["text"],
                            "x-anthropic-billing-header: holon"
                        );
                    }
                    let conversation = build_anthropic_wire_conversation(
                        &request,
                        can_mark_turn_scoped_context(&system, enabled),
                    );
                    let marker =
                        rolling_conversation_cache_marker(&conversation, strategy, enabled);
                    let messages = build_anthropic_messages(&conversation, marker, enabled);
                    let payload = json!({ "system": system, "messages": messages });
                    assert_eq!(
                        count_payload_cache_controls(&payload),
                        if enabled { (2, 2) } else { (0, 0) },
                    );
                    assert_eq!(payload.to_string().matches("current turn").count(), 1);
                }
            }
        }
    }
}

#[test]
fn inference_time_is_after_history_and_outside_cache_boundary() {
    for strategy in [
        AnthropicCacheStrategy::MessagesNative,
        AnthropicCacheStrategy::ClaudeCodePromptCache,
    ] {
        for cache_control in [false, true] {
            let mut request = turn_scoped_tail_request();
            request
                .conversation
                .push(ConversationMessage::UserBlocks(vec![PromptContentBlock {
                    text: "current_time: 2026-10-08T23:59:59+08:00\ntimezone: Asia/Shanghai".into(),
                    stability: PromptStability::TurnScoped,
                    cache_breakpoint: false,
                }]));
            let system = build_anthropic_system(&request, strategy, cache_control);
            let conversation = build_anthropic_wire_conversation(
                &request,
                can_mark_turn_scoped_context(&system, cache_control),
            );
            let marker = rolling_conversation_cache_marker(&conversation, strategy, cache_control);
            if let Some((message_index, _)) = marker {
                assert!(message_index < conversation.len() - 1);
            }
            let messages = build_anthropic_messages(&conversation, marker, cache_control);
            let time = &messages.last().unwrap().content[0];
            assert!(time["text"].as_str().unwrap().contains("23:59:59+08:00"));
            assert!(time.get("cache_control").is_none());
            assert!(!system.to_string().contains("current_time"));
            let payload = json!({ "system": system, "messages": messages });
            let (system_markers, message_markers) = count_payload_cache_controls(&payload);
            assert!(system_markers + message_markers <= 4);

            request
                .conversation
                .push(ConversationMessage::AssistantBlocks(vec![
                    ModelBlock::Text {
                        text: "continue".into(),
                    },
                ]));
            request
                .conversation
                .push(ConversationMessage::UserText("next input".into()));
            request
                .conversation
                .push(ConversationMessage::UserBlocks(vec![PromptContentBlock {
                    text: "current_time: 2026-10-09T00:00:01+08:00\ntimezone: Asia/Shanghai".into(),
                    stability: PromptStability::TurnScoped,
                    cache_breakpoint: false,
                }]));
            let next_system = build_anthropic_system(&request, strategy, cache_control);
            assert_eq!(next_system, system);
            let next = build_anthropic_wire_conversation(
                &request,
                can_mark_turn_scoped_context(&next_system, cache_control),
            );
            assert_eq!(
                serde_json::to_value(build_anthropic_messages(
                    &next[..conversation.len()],
                    None,
                    cache_control,
                ))
                .unwrap(),
                serde_json::to_value(build_anthropic_messages(&conversation, None, cache_control,))
                    .unwrap(),
            );
            let next_marker = rolling_conversation_cache_marker(&next, strategy, cache_control);
            if let Some((message_index, _)) = next_marker {
                assert!(message_index < next.len() - 1);
            }
            let next_messages = build_anthropic_messages(&next, next_marker, cache_control);
            assert!(next_messages.last().unwrap().content[0]
                .get("cache_control")
                .is_none());
        }
    }
}

#[test]
fn turn_scoped_context_precedes_history_for_both_strategies() {
    let request = turn_scoped_tail_request();
    for strategy in [
        AnthropicCacheStrategy::MessagesNative,
        AnthropicCacheStrategy::ClaudeCodePromptCache,
    ] {
        let wire_conversation = build_anthropic_wire_conversation(&request, true);
        let rolling_cache_marker =
            rolling_conversation_cache_marker(&wire_conversation, strategy, true);
        let messages = build_anthropic_messages(&wire_conversation, rolling_cache_marker, true);

        // The stripped history starts with an assistant round, so the
        // transport keeps a leading user placeholder.
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content[0]["text"], json!("current turn"));
        assert_eq!(
            messages[0].content[0]["cache_control"],
            json!({"type":"ephemeral"})
        );
        assert_eq!(
            messages[0].content[1]["text"],
            json!("Continue using the context above.")
        );
        // The rolling marker stays on the latest tool result.
        assert_eq!(
            messages[2].content[0]["cache_control"],
            json!({ "type": "ephemeral" })
        );
        assert_eq!(messages[2].content.as_array().unwrap().len(), 1);

        // Both strategies carry non-TurnScoped context in the system
        // prefix, never TurnScoped content.
        let system = build_anthropic_system(&request, strategy, true);
        let system_text = system
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(system_text.contains("agent context"));
        assert!(!system_text.contains("current turn"));
    }
}

#[test]
fn turn_scoped_prefix_is_reusable_across_provider_rounds() {
    for strategy in [
        AnthropicCacheStrategy::MessagesNative,
        AnthropicCacheStrategy::ClaudeCodePromptCache,
    ] {
        let mut request = turn_scoped_tail_request();
        for round in 0..4 {
            let conversation = build_anthropic_wire_conversation(&request, true);
            let marker = rolling_conversation_cache_marker(&conversation, strategy, true);
            let messages = build_anthropic_messages(&conversation, marker, true);
            let payload = json!({
                "system": build_anthropic_system(&request, strategy, true),
                "messages": messages,
            });
            assert_eq!(count_payload_cache_controls(&payload), (2, 2));
            assert_eq!(messages[0].content[0]["text"], "current turn");
            assert_eq!(messages[0].content[0]["cache_control"]["type"], "ephemeral");
            assert_eq!(
                payload["messages"]
                    .to_string()
                    .matches("current turn")
                    .count(),
                1
            );
            let (marker_message, marker_block) = marker.unwrap();
            assert_eq!(
                messages[marker_message].content[marker_block]["cache_control"]["type"],
                "ephemeral"
            );
            request
                .conversation
                .push(ConversationMessage::AssistantBlocks(vec![
                    ModelBlock::Text {
                        text: format!("round {round}"),
                    },
                ]));
            request
                .conversation
                .push(ConversationMessage::UserText(format!("continue {round}")));
            let next = build_anthropic_wire_conversation(&request, true);
            let next_messages = build_anthropic_messages(
                &next,
                rolling_conversation_cache_marker(&next, strategy, true),
                true,
            );
            assert_eq!(messages[0].content, next_messages[0].content);
            // The old history, except its moving tail marker, is a
            // prefix of the next request.
            for (old, new) in messages.iter().zip(&next_messages).take(messages.len() - 1) {
                assert_eq!(old.role, new.role);
                assert_eq!(old.content, new.content);
            }
        }

        request.prompt_frame.context_blocks[1].text = "next turn".into();
        if let ConversationMessage::UserBlocks(blocks) = &mut request.conversation[0] {
            blocks[1].text = "next turn".into();
        }
        let next = build_anthropic_wire_conversation(&request, true);
        let next_messages = build_anthropic_messages(
            &next,
            rolling_conversation_cache_marker(&next, strategy, true),
            true,
        );
        assert_eq!(next_messages[0].content[0]["text"], "next turn");
        assert!(!serde_json::to_string(&next_messages)
            .unwrap()
            .contains("current turn"));
    }
}

#[test]
fn turn_scoped_prefix_handles_unmaterialized_and_cache_disabled() {
    let mut request = turn_scoped_tail_request();
    request.conversation = vec![ConversationMessage::UserText("hello".into())];
    let uncached = build_anthropic_wire_conversation(&request, false);
    let messages = build_anthropic_messages(&uncached, None, false);
    assert_eq!(messages[0].content[0]["text"], "current turn");
    assert!(messages[0].content[0].get("cache_control").is_none());
    assert_eq!(messages[0].content[1]["text"], "hello");
    assert_eq!(messages[0].content.as_array().unwrap().len(), 2);

    request.conversation.clear();
    let empty = build_anthropic_wire_conversation(&request, true);
    let messages = build_anthropic_messages(&empty, None, true);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content[0]["text"], "current turn");
}

#[test]
fn turn_scoped_prefix_reserves_rolling_breakpoint_budget() {
    let request = turn_scoped_tail_request();
    let mut system = build_anthropic_system(&request, AnthropicCacheStrategy::MessagesNative, true);
    assert!(can_mark_turn_scoped_context(&system, true));
    system
        .as_array_mut()
        .unwrap()
        .push(cacheable_text_block("third system marker"));
    assert!(!can_mark_turn_scoped_context(&system, true));
    assert!(!can_mark_turn_scoped_context(&system, false));

    let conversation =
        build_anthropic_wire_conversation(&request, can_mark_turn_scoped_context(&system, true));
    let marker = rolling_conversation_cache_marker(
        &conversation,
        AnthropicCacheStrategy::MessagesNative,
        true,
    );
    let messages = build_anthropic_messages(&conversation, marker, true);
    assert!(messages[0].content[0].get("cache_control").is_none());
    let payload = json!({"system": system, "messages": messages});
    assert_eq!(count_payload_cache_controls(&payload), (3, 1));
}

#[test]
fn messages_native_system_includes_stable_context_without_materialization() {
    let mut request = turn_scoped_tail_request();
    request.prompt_frame.system_blocks.clear();
    request.conversation = vec![ConversationMessage::UserText("hi".to_string())];

    let system = build_anthropic_system(&request, AnthropicCacheStrategy::MessagesNative, true);
    let blocks = system.as_array().unwrap();
    assert_eq!(
        blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>(),
        vec!["stable system", "agent context"]
    );

    // An unmaterialized conversation no longer silently drops context on
    // the native path: the stable part rides the system prefix and the
    // TurnScoped part rides the message prefix.
    let conversation = build_anthropic_wire_conversation(&request, true);
    let messages = build_anthropic_messages(
        &conversation,
        rolling_conversation_cache_marker(
            &conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        true,
    );
    assert_eq!(messages[0].content[0]["text"], json!("current turn"));
    assert_eq!(messages[0].content[1]["text"], json!("hi"));
}

#[test]
fn stable_only_context_keeps_placeholder_and_no_tail() {
    let mut request = turn_scoped_tail_request();
    request.prompt_frame.context_blocks.truncate(1);
    if let Some(ConversationMessage::UserBlocks(blocks)) = request.conversation.first_mut() {
        blocks.truncate(1);
    }

    assert!(turn_scoped_context_blocks(&request).is_empty());
    let wire_conversation = build_anthropic_wire_conversation(&request, true);
    assert!(matches!(
        wire_conversation.first(),
        Some(ConversationMessage::UserText(text)) if text == "Continue using the context above."
    ));
    assert!(wire_conversation.len() >= 3);
}

#[test]
fn api_response_block_preserves_text_form_dsml_tool_calls_as_text() {
    let block = ApiResponseBlock {
        kind: "text".to_string(),
        text: Some(
            r#"<｜｜DSML｜｜tool_calls>
<｜｜DSML｜｜invoke name="WebFetch">
<｜｜DSML｜｜parameter name="url" string="true">https://example.com</｜｜DSML｜｜parameter>
</｜｜DSML｜｜invoke>
</｜｜DSML｜｜tool_calls>"#
                .to_string(),
        ),
        thinking: None,
        signature: None,
        data: None,
        id: None,
        name: None,
        input: None,
        ..Default::default()
    };

    let model_block = api_response_block_to_model(block, None).expect("text block should be kept");
    match model_block {
        ModelBlock::Text { text } => {
            assert!(text.contains("<｜｜DSML｜｜tool_calls>"));
            assert!(text.contains("WebFetch"));
        }
        other => panic!("unexpected block: {other:?}"),
    }
}

#[test]
fn anthropic_response_text_form_tool_call_violation_cases() {
    const TEXT_FORM: &str =
        "<tool_call>\n<function=ExecCommand>\n{\"cmd\":\"echo ok\"}\n</function>\n</tool_call>";
    struct Case {
        case: &'static str,
        text: &'static str,
        native_tool_use: bool,
        stop_reason: Option<&'static str>,
        requires_tool_use: bool,
        expected: bool,
    }
    let html_escaped =
        "&lt;tool_call&gt;&lt;function=ExecCommand&gt;{}&lt;/function&gt;&lt;/tool_call&gt;";
    let cases = [
        Case {
            case: "raw text-form flags for tool_use stop with tool-use requirement",
            text: TEXT_FORM,
            native_tool_use: false,
            stop_reason: Some("tool_use"),
            requires_tool_use: true,
            expected: true,
        },
        Case {
            case: "end_turn stop does not flag",
            text: TEXT_FORM,
            native_tool_use: false,
            stop_reason: Some("end_turn"),
            requires_tool_use: true,
            expected: false,
        },
        Case {
            case: "tool-use requirement disabled does not flag",
            text: TEXT_FORM,
            native_tool_use: false,
            stop_reason: Some("tool_use"),
            requires_tool_use: false,
            expected: false,
        },
        Case {
            case: "html-escaped text-form flags",
            text: html_escaped,
            native_tool_use: false,
            stop_reason: Some("tool_use"),
            requires_tool_use: true,
            expected: true,
        },
        Case {
            case: "native tool_use block does not flag",
            text: "",
            native_tool_use: true,
            stop_reason: Some("tool_use"),
            requires_tool_use: true,
            expected: false,
        },
    ];
    for case in &cases {
        let mut blocks = vec![ApiResponseBlock {
            kind: "text".to_string(),
            text: Some(case.text.to_string()),
            thinking: None,
            signature: None,
            data: None,
            id: None,
            name: None,
            input: None,
            ..Default::default()
        }];
        if case.native_tool_use {
            blocks.push(ApiResponseBlock {
                kind: "tool_use".to_string(),
                text: None,
                thinking: None,
                signature: None,
                data: None,
                id: Some("toolu_1".to_string()),
                name: Some("ExecCommand".to_string()),
                input: Some(json!({ "cmd": "echo ok" })),
                ..Default::default()
            });
        }
        assert_eq!(
            anthropic_response_has_text_form_tool_call_violation(
                &blocks,
                case.stop_reason,
                case.requires_tool_use,
            ),
            case.expected,
            "case: {}",
            case.case
        );
    }
}

#[test]
fn build_anthropic_messages_skips_empty_provider_visible_messages() {
    let conversation = vec![
        ConversationMessage::UserText("inspect".to_string()),
        ConversationMessage::AssistantBlocks(Vec::new()),
        ConversationMessage::UserText("continue".to_string()),
    ];

    let messages = build_anthropic_messages(
        &conversation,
        rolling_conversation_cache_marker(
            &conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        true,
    );

    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[0].content[0]["text"], "inspect");
    assert_eq!(messages[1].role, "user");
    assert_eq!(messages[1].content[0]["text"], "continue");
    assert!(messages.iter().all(|message| {
        message
            .content
            .as_array()
            .is_some_and(|content| !content.is_empty())
    }));
}

#[test]
fn build_anthropic_messages_lowers_user_image_content_blocks() {
    let conversation = vec![ConversationMessage::UserImage {
        prompt: "Describe the visible error dialog.".to_string(),
        media_type: "image/png".to_string(),
        data_base64: "iVBORw0KGgo=".to_string().into(),
        optional_history: false,
    }];

    let messages = build_anthropic_messages(
        &conversation,
        rolling_conversation_cache_marker(
            &conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        true,
    );

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[0].content[0]["type"], "text");
    assert_eq!(
        messages[0].content[0]["text"],
        "Describe the visible error dialog."
    );
    assert_eq!(
        messages[0].content[0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(messages[0].content[1]["type"], "image");
    assert_eq!(messages[0].content[1]["source"]["type"], "base64");
    assert_eq!(messages[0].content[1]["source"]["media_type"], "image/png");
    assert_eq!(messages[0].content[1]["source"]["data"], "iVBORw0KGgo=");
    assert!(messages[0].content[1].get("cache_control").is_none());
}

#[test]
fn build_anthropic_messages_preserves_tool_only_round_before_interjection() {
    let conversation = vec![
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "toolu_1".to_string(),
            name: "ExecCommand".to_string(),
            input: json!({ "cmd": "printf ok" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "toolu_1".to_string(),
            content: "ok".to_string(),
            is_error: false,
            error: None,
        }]),
        ConversationMessage::UserText(
            "[Operator message received while this turn was in progress]\ncontinue".to_string(),
        ),
    ];

    let messages = build_anthropic_messages(
        &conversation,
        rolling_conversation_cache_marker(
            &conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        true,
    );

    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].role, "assistant");
    assert_eq!(messages[0].content[0]["type"], "tool_use");
    assert_eq!(messages[0].content[0]["id"], "toolu_1");
    assert_eq!(messages[1].role, "user");
    assert_eq!(messages[1].content[0]["type"], "tool_result");
    assert_eq!(messages[1].content[0]["tool_use_id"], "toolu_1");
    assert_eq!(messages[2].role, "user");
    assert!(messages[2].content[0]["text"]
        .as_str()
        .is_some_and(|text| text.contains("Operator message received")));
}

#[test]
fn build_anthropic_messages_orphan_tool_round_repair_cases() {
    let orphan_tool_use = |id: &str| {
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: id.to_string(),
            name: "ExecCommand".to_string(),
            input: json!({ "cmd": "printf ok" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }])
    };

    struct Case {
        case: &'static str,
        conversation: Vec<ConversationMessage>,
        expected_len: usize,
        repaired_tail: bool,
    }
    let cases = [
        Case {
            case: "synthesizes tool_result for orphaned tool_use mid-conversation",
            conversation: vec![
                ConversationMessage::UserText("start".to_string()),
                orphan_tool_use("toolu_orphan"),
                ConversationMessage::UserText("Continue using the context above.".to_string()),
            ],
            expected_len: 3,
            repaired_tail: true,
        },
        Case {
            case: "appends tool_results when orphan ends conversation",
            conversation: vec![orphan_tool_use("toolu_tail")],
            expected_len: 2,
            repaired_tail: true,
        },
        Case {
            case: "leaves completed tool round untouched",
            conversation: vec![
                orphan_tool_use("toolu_done"),
                ConversationMessage::UserToolResults(vec![ToolResultBlock {
                    tool_use_id: "toolu_done".to_string(),
                    content: "ok".to_string(),
                    is_error: false,
                    error: None,
                }]),
            ],
            expected_len: 2,
            repaired_tail: false,
        },
    ];
    for case in &cases {
        let messages = build_anthropic_messages(&case.conversation, None, false);

        assert_eq!(messages.len(), case.expected_len, "case: {}", case.case);
        let tail = &messages[case.expected_len - 1];
        assert_eq!(tail.role, "user", "case: {}", case.case);
        let blocks = tail.content.as_array().unwrap();
        assert_eq!(blocks[0]["type"], "tool_result", "case: {}", case.case);
        assert_eq!(
            blocks[0]["is_error"], case.repaired_tail,
            "case: {}",
            case.case
        );
        if case.repaired_tail {
            assert!(
                blocks[0]["content"].as_str().is_some_and(
                    |content| content == crate::provider::INCOMPLETE_TOOL_RESULT_SENTINEL
                ),
                "case: {}",
                case.case
            );
        } else {
            assert_eq!(
                blocks[0]["tool_use_id"], "toolu_done",
                "case: {}",
                case.case
            );
        }
    }

    // The mid-conversation repair keeps the assistant tool_use round and
    // synthesizes a sentinel tool_result plus follow-up text for the tail.
    let mid = build_anthropic_messages(&cases[0].conversation.clone(), None, false);
    assert_eq!(mid[1].role, "assistant");
    assert_eq!(mid[1].content[0]["type"], "tool_use");
    assert_eq!(mid[1].content[0]["id"], "toolu_orphan");
    assert_eq!(mid[2].content[0]["tool_use_id"], "toolu_orphan");
    assert_eq!(mid[2].content[1]["type"], "text");
}
#[test]
fn build_anthropic_messages_moves_rolling_cache_marker_to_repaired_tail() {
    let conversation = vec![
        ConversationMessage::UserText("start".to_string()),
        ConversationMessage::AssistantBlocks(vec![
            ModelBlock::Text {
                text: "checking".to_string(),
            },
            ModelBlock::ToolUse {
                id: "toolu_tail".to_string(),
                name: "ExecCommand".to_string(),
                input: json!({ "cmd": "printf ok" }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            },
        ]),
    ];

    for strategy in [
        AnthropicCacheStrategy::ClaudeCodePromptCache,
        AnthropicCacheStrategy::MessagesNative,
    ] {
        let messages = build_anthropic_messages(
            &conversation,
            rolling_conversation_cache_marker(&conversation, strategy, true),
            true,
        );

        assert_eq!(messages.len(), 3, "{strategy:?}");
        assert_eq!(messages[2].role, "user", "{strategy:?}");
        assert_eq!(
            messages[2].content[0]["type"], "tool_result",
            "{strategy:?}"
        );
        assert!(
            messages[1].content.as_array().is_some_and(|blocks| blocks
                .iter()
                .all(|block| block.get("cache_control").is_none())),
            "orphaned assistant must not keep the cache_control marker ({strategy:?})"
        );
        assert_eq!(
            messages[2].content[0]["cache_control"],
            json!({ "type": "ephemeral" }),
            "repaired tail must carry the transferred marker ({strategy:?})"
        );
        let marker_count = messages
            .iter()
            .filter_map(|message| message.content.as_array())
            .flatten()
            .filter(|block| block.get("cache_control").is_some())
            .count();
        assert_eq!(marker_count, 1, "{strategy:?}");
    }
}

#[test]
fn anthropic_response_missing_tool_call_blocks_detects_zero_block_tool_use_stop() {
    let text = ApiResponseBlock {
        kind: "text".to_string(),
        text: Some("done".to_string()),
        ..Default::default()
    };
    let thinking = ApiResponseBlock {
        kind: "thinking".to_string(),
        thinking: Some("checking".to_string()),
        ..Default::default()
    };
    let tool_use = ApiResponseBlock {
        kind: "tool_use".to_string(),
        id: Some("toolu_1".to_string()),
        ..Default::default()
    };
    let server_tool_use = ApiResponseBlock {
        kind: "server_tool_use".to_string(),
        ..Default::default()
    };

    assert!(anthropic_response_missing_tool_call_blocks(
        &[text.clone()],
        Some("tool_use"),
        true
    ));
    assert!(anthropic_response_missing_tool_call_blocks(
        &[thinking, text],
        Some("tool_use"),
        true
    ));
    assert!(!anthropic_response_missing_tool_call_blocks(
        &[tool_use],
        Some("tool_use"),
        true
    ));
    assert!(!anthropic_response_missing_tool_call_blocks(
        &[server_tool_use],
        Some("tool_use"),
        true
    ));
    assert!(!anthropic_response_missing_tool_call_blocks(
        &[ApiResponseBlock::default()],
        Some("tool_use"),
        false
    ));
    assert!(!anthropic_response_missing_tool_call_blocks(
        &[ApiResponseBlock::default()],
        Some("end_turn"),
        true
    ));
}

#[test]
fn rolling_cache_marker_does_not_mutate_provider_conversation() {
    let conversation = vec![ConversationMessage::UserBlocks(vec![PromptContentBlock {
        text: "reusable agent context".to_string(),
        stability: PromptStability::AgentScoped,
        cache_breakpoint: false,
    }])];

    let messages = build_anthropic_messages(
        &conversation,
        rolling_conversation_cache_marker(
            &conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        true,
    );

    assert_eq!(
        messages[0].content[0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    let ConversationMessage::UserBlocks(blocks) = &conversation[0] else {
        panic!("conversation should remain user blocks");
    };
    assert!(!blocks[0].cache_breakpoint);
}

#[test]
fn anthropic_request_payload_for_fingerprints_is_wire_object() {
    let request = ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame {
            system_prompt: "unused plain system".to_string(),
            system_blocks: vec![PromptContentBlock {
                text: "System instruction".to_string(),
                stability: PromptStability::Stable,
                cache_breakpoint: true,
            }],
            context_blocks: vec![],
            cache: None,
        },
        conversation: vec![ConversationMessage::UserText("Hello".to_string())],
        tools: vec![],
        native_web_search: None,
        response_format: None,
    };

    let request_payload = anthropic_request_payload_for_test(&request);

    assert!(request_payload.is_object());
    assert!(request_payload.get("system").is_some());
    assert!(request_payload.get("messages").is_some());
    let fingerprint =
        canonical_prefix_fingerprint(&request_payload, CacheBreakpointPath::System(0));
    assert!(!fingerprint.is_empty());
    assert_ne!(
        fingerprint,
        canonical_prefix_fingerprint(
            &Value::String("response body".to_string()),
            CacheBreakpointPath::System(0)
        )
    );
}

#[test]
fn test_collect_anthropic_cache_diagnostics_initial_request() {
    let request = ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame {
            system_prompt: "You are a helpful assistant.".to_string(),
            system_blocks: vec![
                PromptContentBlock {
                    text: "System instruction 1".to_string(),
                    stability: PromptStability::Stable,
                    cache_breakpoint: true,
                },
                PromptContentBlock {
                    text: "System instruction 2".to_string(),
                    stability: PromptStability::AgentScoped,
                    cache_breakpoint: false,
                },
            ],
            context_blocks: vec![PromptContentBlock {
                text: "Context information".to_string(),
                stability: PromptStability::Stable,
                cache_breakpoint: false,
            }],
            cache: None,
        },
        conversation: vec![ConversationMessage::UserText(
            "Hello, how are you?".to_string(),
        )],
        tools: vec![],
        native_web_search: None,
        response_format: None,
    };

    let request_payload = anthropic_request_payload_for_test(&request);
    let diagnostics = collect_anthropic_cache_diagnostics(
        &request,
        &request.conversation,
        rolling_conversation_cache_marker(
            &request.conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        &request_payload,
        "claude-sonnet-4-6",
        AnthropicCacheStrategy::MessagesNative,
        &[],
    );

    assert_eq!(diagnostics.tools_count, 0);
    assert_eq!(diagnostics.system_block_count, 2);
    assert!(diagnostics.estimated_system_tokens > 0);
    assert_eq!(diagnostics.conversation_message_count, 1);
    assert!(!diagnostics.cache_breakpoints.is_empty());
    assert_eq!(diagnostics.cache_breakpoints.len(), 2);
    assert_eq!(
        diagnostics.cache_breakpoints[0].location,
        "system_blocks[0]"
    );
    assert_eq!(diagnostics.cache_breakpoints[0].stability, "stable");
    assert_eq!(
        diagnostics.cache_breakpoints[0].provider_payload_path,
        "system[0]"
    );
    assert_eq!(diagnostics.cache_breakpoints[0].block_kind, "system_text");
    assert!(!diagnostics.cache_breakpoints[0]
        .canonical_prefix_fingerprint
        .is_empty());
    assert_eq!(
        diagnostics.cache_breakpoints[1].location,
        "messages[0].content[0]"
    );
    assert_eq!(
        diagnostics.cache_breakpoints[1].stability,
        "conversation_tail"
    );
    assert!(diagnostics.tokens_before_last_breakpoint > 0);
    assert_eq!(diagnostics.tokens_after_last_breakpoint, 0);
    assert_eq!(diagnostics.rolling_marker_lag_messages, 0);
    assert!(diagnostics.rolling_marker_at_tail);
    let serialized = serde_json::to_value(&diagnostics).unwrap();
    assert_eq!(serialized["turn_scoped_context_tail_blocks"], 0);
    assert_eq!(serialized["turn_scoped_context_prefix_blocks"], 0);

    let mut previous_record = serialized;
    previous_record
        .as_object_mut()
        .unwrap()
        .remove("turn_scoped_context_prefix_blocks");
    previous_record["turn_scoped_context_tail_blocks"] = json!(2);
    let restored: AnthropicPromptCacheDiagnostics =
        serde_json::from_value(previous_record).unwrap();
    assert_eq!(restored.turn_scoped_context_tail_blocks, 2);
    assert_eq!(restored.turn_scoped_context_prefix_blocks, 0);
}

#[test]
fn test_collect_anthropic_cache_diagnostics_continuation_with_breakpoints() {
    let request = ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame {
            system_prompt: "You are a helpful assistant.".to_string(),
            system_blocks: vec![
                PromptContentBlock {
                    text: "System instruction 1".to_string(),
                    stability: PromptStability::Stable,
                    cache_breakpoint: true,
                },
                PromptContentBlock {
                    text: "System instruction 2".to_string(),
                    stability: PromptStability::AgentScoped,
                    cache_breakpoint: true,
                },
            ],
            context_blocks: vec![PromptContentBlock {
                text: "Context information".to_string(),
                stability: PromptStability::Stable,
                cache_breakpoint: false,
            }],
            cache: None,
        },
        conversation: vec![
            ConversationMessage::UserBlocks(vec![PromptContentBlock {
                text: "User message content".to_string(),
                stability: PromptStability::TurnScoped,
                cache_breakpoint: true,
            }]),
            ConversationMessage::AssistantBlocks(vec![ModelBlock::Text {
                text: "I'm doing well, thank you!".to_string(),
            }]),
        ],
        tools: vec![],
        native_web_search: None,
        response_format: None,
    };

    let request_payload = anthropic_request_payload_for_test(&request);
    let diagnostics = collect_anthropic_cache_diagnostics(
        &request,
        &request.conversation,
        rolling_conversation_cache_marker(
            &request.conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        &request_payload,
        "claude-sonnet-4-6",
        AnthropicCacheStrategy::MessagesNative,
        &[],
    );

    assert_eq!(diagnostics.system_block_count, 2);
    assert!(diagnostics.cache_breakpoints.len() <= 10);
    assert!(diagnostics.cache_breakpoints.len() > 0);

    // Check that breakpoints include system blocks
    let system_breakpoints: Vec<_> = diagnostics
        .cache_breakpoints
        .iter()
        .filter(|bp| bp.location.starts_with("system_blocks"))
        .collect();
    assert_eq!(system_breakpoints.len(), 2);

    // Check token distribution
    assert!(diagnostics.tokens_before_last_breakpoint > 0);
    // Marker sits at the conversation tail, so no tracked tokens follow it.
    assert_eq!(diagnostics.tokens_after_last_breakpoint, 0);
    assert_eq!(diagnostics.rolling_marker_lag_messages, 0);
    assert!(diagnostics.rolling_marker_at_tail);
}

fn anthropic_request_payload_for_test(request: &ProviderTurnRequest) -> Value {
    let rolling_cache_marker = rolling_conversation_cache_marker(
        &request.conversation,
        AnthropicCacheStrategy::MessagesNative,
        true,
    );
    let body = MessagesRequest {
        model: "claude-sonnet-4-6",
        max_tokens: 4096,
        thinking: None,
        output_config: None,
        stream: true,
        system: if request.prompt_frame.has_structured_system_blocks() {
            Value::Array(
                request
                    .prompt_frame
                    .system_blocks
                    .iter()
                    .map(|block| prompt_block_to_anthropic_content(block, true))
                    .collect(),
            )
        } else {
            Value::String(request.prompt_frame.system_prompt.clone())
        },
        messages: build_anthropic_messages(&request.conversation, rolling_cache_marker, true),
        tools: build_anthropic_tools(request),
        tool_choice: anthropic_response_format_tool_choice(request),
        betas: Vec::new(),
        metadata: None,
        temperature: None,
        context_management: None,
    };
    serde_json::to_value(body).expect("test request payload should serialize")
}

#[test]
fn anthropic_request_payload_lowers_native_web_search_tool_cases() {
    let cases = [
        (
            "anthropic backend",
            ProviderNativeWebSearchKind::Anthropic,
            "anthropic_native",
            "anthropic/claude-test",
            "anthropic_web_search",
        ),
        (
            "deepseek-anthropic backend",
            ProviderNativeWebSearchKind::DeepSeek,
            "deepseek",
            "deepseek@default/deepseek-v4-pro",
            "deepseek_web_search",
        ),
    ];
    for (case, kind, provider_id, provider_model_ref, backend_kind) in cases {
        let mut request = ProviderTurnRequest::plain(
            "system",
            vec![ConversationMessage::UserText("search the web".into())],
            vec![],
        );
        request.native_web_search = Some(ProviderNativeWebSearchRequest {
            kind,
            provider_id: provider_id.into(),
            provider_model_ref: provider_model_ref.into(),
            advertised_tool_type: "web_search_20250305".into(),
            backend_kind: backend_kind.into(),
            max_results: None,
        });

        let payload = anthropic_request_payload_for_test(&request);

        assert!(
            payload["tools"]
                .as_array()
                .expect("tools should be an array")
                .iter()
                .any(|tool| tool == &json!({ "type": "web_search_20250305", "name": "web_search" })),
            "case: {}",
            case
        );
    }
}

#[test]
fn anthropic_sse_parser_accumulates_text_usage_and_tool_json() {
    let stream = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":3}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hel\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"ExecCommand\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"cmd\\\":\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"echo ok\\\"}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":7}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
    let events = SseParser::default()
        .push(stream.as_bytes())
        .expect("stream should parse");
    let mut accumulator = AnthropicStreamAccumulator::default();
    for event in events {
        accumulator
            .apply(event, "anthropic/claude-test", "https://example.test", None)
            .expect("event should accumulate");
    }

    let response = accumulator
        .finish(
            "anthropic",
            "anthropic/claude-test",
            "https://example.test",
            None,
        )
        .expect("stream should finish");

    assert_eq!(response.stop_reason.as_deref(), Some("tool_use"));
    assert_eq!(
        response.usage.as_ref().and_then(|usage| usage.input_tokens),
        Some(3)
    );
    assert_eq!(
        response
            .usage
            .as_ref()
            .and_then(|usage| usage.output_tokens),
        Some(7)
    );
    assert_eq!(response.content[0].text.as_deref(), Some("hello"));
    assert_eq!(response.content[1].kind, "tool_use");
    assert_eq!(
        response.content[1].input.as_ref(),
        Some(&json!({ "cmd": "echo ok" }))
    );
}

#[test]
fn anthropic_sse_parser_stops_at_message_stop_independent_of_chunk_boundaries() {
    let terminal = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    for tail in [
            b"data: {not valid json}\n\n".as_slice(),
            b"data: {\"type\":",
            b"data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n",
            b"data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"late\"}}\n\n",
        ] {
            let mut body = terminal.as_bytes().to_vec();
            body.extend_from_slice(tail);
            for chunk_size in [body.len(), 1, 7] {
                let mut parser = SseParser::default();
                let mut kinds = Vec::new();
                for chunk in body.chunks(chunk_size) {
                    let events = parser.push(chunk).expect("do not parse beyond message_stop");
                    kinds.extend(events.into_iter().map(|event| event.kind));
                    if kinds.last().map(String::as_str) == Some("message_stop") {
                        break;
                    }
                }
                assert_eq!(kinds, ["message_start", "message_stop"]);
                assert!(parser.push(tail).expect("ignore later chunks").is_empty());
                assert!(parser.finish().expect("ignore trailing frame").is_empty());
            }
        }
}

#[test]
fn anthropic_empty_completed_stream_is_retryable_and_preserves_usage() {
    let stream = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":3}}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":893}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
    let events = SseParser::default()
        .push(stream.as_bytes())
        .expect("stream should parse");
    let mut accumulator = AnthropicStreamAccumulator::default();
    for event in events {
        accumulator
            .apply(event, "anthropic/claude-test", "https://example.test", None)
            .expect("event should accumulate");
    }
    let parsed = accumulator
        .finish(
            "anthropic",
            "anthropic/claude-test",
            "https://example.test",
            None,
        )
        .expect("stream should finish");
    let request = ProviderTurnRequest::plain("system", Vec::new(), Vec::new());
    let error = anthropic_messages_response_to_turn_response(
        parsed,
        None,
        &request,
        &[],
        None,
        &json!({}),
        "anthropic",
        "claude-test",
        AnthropicCacheStrategy::MessagesNative,
        &[],
        "anthropic/claude-test",
        "https://example.test",
        true,
        None,
    )
    .expect_err("empty completed stream should fail");

    let classification = crate::provider::retry::classify_provider_error(&error);
    assert_eq!(classification.kind, ProviderFailureKind::EmptyResponse);
    assert_eq!(classification.disposition, RetryDisposition::Retryable);
    assert_eq!(
        crate::provider::provider_error_token_usage(&error)
            .map(|usage| (usage.input_tokens, usage.output_tokens)),
        Some((3, 893))
    );
}

#[test]
fn anthropic_nonempty_unsupported_block_remains_fail_fast() {
    let parsed = MessagesResponse {
        content: vec![ApiResponseBlock {
            kind: "unsupported_provider_block".into(),
            ..Default::default()
        }],
        usage: Some(ApiUsage {
            input_tokens: Some(3),
            output_tokens: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let request = ProviderTurnRequest::plain("system", Vec::new(), Vec::new());
    let error = anthropic_messages_response_to_turn_response(
        parsed,
        None,
        &request,
        &[],
        None,
        &json!({}),
        "anthropic",
        "claude-test",
        AnthropicCacheStrategy::MessagesNative,
        &[],
        "anthropic/claude-test",
        "https://example.test",
        false,
        None,
    )
    .expect_err("unsupported block should fail");

    let classification = crate::provider::retry::classify_provider_error(&error);
    assert_eq!(classification.kind, ProviderFailureKind::InvalidResponse);
    assert_eq!(classification.disposition, RetryDisposition::FailFast);
}

#[test]
fn anthropic_empty_stream_model_context_window_exceeded_maps_to_non_retryable_context_overflow() {
    let parsed = MessagesResponse {
        id: Some("msg_bigmodel_overflow".into()),
        content: Vec::new(),
        stop_reason: Some("model_context_window_exceeded".into()),
        usage: Some(ApiUsage {
            input_tokens: Some(0),
            output_tokens: Some(0),
            ..Default::default()
        }),
        context_management: None,
    };
    let request = ProviderTurnRequest::plain("system", Vec::new(), Vec::new());
    let error = anthropic_messages_response_to_turn_response(
        parsed,
        None,
        &request,
        &[],
        None,
        &json!({}),
        "bigmodel",
        "glm-4.6v",
        AnthropicCacheStrategy::MessagesNative,
        &[],
        "bigmodel@default/glm-4.6v",
        "https://open.bigmodel.cn/api/anthropic/v1/messages",
        true,
        None,
    )
    .expect_err("empty model_context_window_exceeded stream must fail");

    let classification = crate::provider::retry::classify_provider_error(&error);
    assert_eq!(classification.kind, ProviderFailureKind::ContractError);
    assert_eq!(classification.disposition, RetryDisposition::FailFast);
    assert!(crate::provider::provider_error_is_context_length_exceeded(
        &error
    ));
    assert!(
        !crate::provider::provider_error_is_http_context_length_exceeded(&error),
        "HTTP 200 SSE context overflow must not be treated as pre-stream HTTP 400/413"
    );
    let diagnostics = crate::provider::provider_transport_diagnostics(&error)
        .expect("empty model_context_window_exceeded must carry diagnostics");
    assert_eq!(diagnostics.status, Some(200));
    assert_eq!(diagnostics.streaming, Some(true));
    assert_eq!(diagnostics.response_stream_started, Some(true));
}

#[test]
fn anthropic_nonempty_stream_model_context_window_exceeded_preserves_output_semantics() {
    let parsed = MessagesResponse {
        id: Some("msg_partial_output".into()),
        content: vec![ApiResponseBlock {
            kind: "text".into(),
            text: Some("Partial answer before hitting window limit.".into()),
            ..Default::default()
        }],
        stop_reason: Some("model_context_window_exceeded".into()),
        usage: Some(ApiUsage {
            input_tokens: Some(12000),
            output_tokens: Some(18),
            ..Default::default()
        }),
        context_management: None,
    };
    let request = ProviderTurnRequest::plain("system", Vec::new(), Vec::new());
    let response = anthropic_messages_response_to_turn_response(
        parsed,
        None,
        &request,
        &[],
        None,
        &json!({}),
        "bigmodel",
        "glm-4.6v",
        AnthropicCacheStrategy::MessagesNative,
        &[],
        "bigmodel@default/glm-4.6v",
        "https://open.bigmodel.cn/api/anthropic/v1/messages",
        true,
        None,
    )
    .expect("non-empty model_context_window_exceeded response must keep output semantics");

    assert_eq!(
        response.stop_reason.as_deref(),
        Some("model_context_window_exceeded")
    );
    assert!(matches!(
        response.blocks.as_slice(),
        [ModelBlock::Text { text }] if text == "Partial answer before hitting window limit."
    ));
}

#[test]
fn normalize_anthropic_session_id_cases() {
    // Safe range keys pass through unchanged.
    assert_eq!(
        normalize_anthropic_session_id(Some("cache-key_123")),
        "cache-key_123"
    );
    // Missing or blank keys fall back to the default.
    assert_eq!(normalize_anthropic_session_id(None), "holon-default");
    assert_eq!(
        normalize_anthropic_session_id(Some(" \n\t ")),
        "holon-default"
    );
    // Short, long, unicode, and escaped keys are normalized in place.
    let short = normalize_anthropic_session_id(Some("abc"));
    assert_ne!(short, "abc");
    assert_normalized_anthropic_session_id(&short);
    assert!(short.starts_with("abc-"));

    let long_key = "safe-key-".repeat(12);
    let long = normalize_anthropic_session_id(Some(&long_key));
    assert_ne!(long, long_key);
    assert_normalized_anthropic_session_id(&long);
    assert!(long.starts_with("safe-key-safe-key"));

    let unicode = normalize_anthropic_session_id(Some("会话-缓存-キー"));
    assert_normalized_anthropic_session_id(&unicode);
    assert!(unicode.starts_with("holon-"));

    let escaped = normalize_anthropic_session_id(Some("cache\"key\\with\nnewline"));
    assert_normalized_anthropic_session_id(&escaped);
    assert!(escaped.starts_with("cache-key-with-newline-"));
    assert_eq!(
        escaped,
        normalize_anthropic_session_id(Some("cache\"key\\with\nnewline"))
    );
}

fn assert_normalized_anthropic_session_id(value: &str) {
    assert!(
        value.len() >= ANTHROPIC_SESSION_ID_MIN_LEN && value.len() <= ANTHROPIC_SESSION_ID_MAX_LEN,
        "session id length should be in provider-compatible range"
    );
    assert!(
        value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "session id should be ASCII metadata-safe"
    );
}

#[test]
fn test_hash_tools_includes_schema_and_freeform_grammar() {
    use holon_domain::{ToolFreeformGrammar, ToolSpec};

    let base_tool = |input_schema: serde_json::Value,
                     freeform_grammar: Option<ToolFreeformGrammar>| ToolSpec {
        name: "test_tool".to_string(),
        description: "A test tool".to_string(),
        input_schema,
        freeform_grammar,
    };

    let schema_only = base_tool(json!({"type": "object", "properties": {}}), None);
    let schema_variant = base_tool(
        json!({"type": "object", "properties": {"new_field": {"type": "string"}}}),
        None,
    );
    let grammar = |syntax: &str, definition: &str| {
        Some(ToolFreeformGrammar {
            syntax: syntax.to_string(),
            definition: definition.to_string(),
        })
    };
    let grammar_v1 = base_tool(
        json!({"type": "object", "properties": {}}),
        grammar("grammar_v1", "definition_v1"),
    );
    let grammar_v2 = base_tool(
        json!({"type": "object", "properties": {}}),
        grammar("grammar_v2", "definition_v2"),
    );

    // Different input_schema should produce different hashes.
    assert_ne!(
        hash_tools(&[schema_only.clone()]),
        hash_tools(&[schema_variant]),
        "tools_hash should differ when input_schema changes"
    );
    // Different freeform_grammar syntax should produce different hashes.
    assert_ne!(
        hash_tools(&[grammar_v1.clone()]),
        hash_tools(&[grammar_v2]),
        "tools_hash should differ when freeform_grammar syntax changes"
    );
    // Tool with freeform_grammar should differ from tool without.
    assert_ne!(
        hash_tools(&[grammar_v1]),
        hash_tools(&[schema_only]),
        "tools_hash should differ when freeform_grammar presence changes"
    );
}

#[test]
fn test_hash_context_by_stability() {
    let blocks = vec![
        PromptContentBlock {
            text: "Stable content".to_string(),
            stability: PromptStability::Stable,
            cache_breakpoint: false,
        },
        PromptContentBlock {
            text: "Agent scoped content".to_string(),
            stability: PromptStability::AgentScoped,
            cache_breakpoint: false,
        },
        PromptContentBlock {
            text: "More stable content".to_string(),
            stability: PromptStability::Stable,
            cache_breakpoint: false,
        },
    ];

    let hashes = hash_context_by_stability(&blocks);

    assert!(hashes.contains_key("stable"));
    assert!(hashes.contains_key("agent_scoped"));
    assert!(!hashes.contains_key("turn_scoped"));
}

#[test]
fn test_estimate_token_distribution() {
    let request = ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame {
            system_prompt: "System prompt".to_string(),
            system_blocks: vec![
                PromptContentBlock {
                    text: "Block 1".to_string(),
                    stability: PromptStability::Stable,
                    cache_breakpoint: true,
                },
                PromptContentBlock {
                    text: "Block 2".to_string(),
                    stability: PromptStability::AgentScoped,
                    cache_breakpoint: false,
                },
            ],
            context_blocks: vec![],
            cache: None,
        },
        conversation: vec![ConversationMessage::UserText("User message".to_string())],
        tools: vec![],
        native_web_search: None,
        response_format: None,
    };

    let request_payload = anthropic_request_payload_for_test(&request);
    let breakpoints = collect_cache_breakpoints(
        &request,
        &request.conversation,
        rolling_conversation_cache_marker(
            &request.conversation,
            AnthropicCacheStrategy::MessagesNative,
            true,
        ),
        &request_payload,
        AnthropicCacheStrategy::MessagesNative,
    );
    let (before, after) = estimate_token_distribution_from_payload(&request_payload, &breakpoints);

    let total = estimate_total_payload_tokens(&request_payload);
    assert_eq!(
        before.saturating_add(after),
        total,
        "before + after should equal total"
    );
}

#[test]
fn test_cache_breakpoints_bounded() {
    let mut system_blocks = vec![];
    for i in 0..20 {
        system_blocks.push(PromptContentBlock {
            text: format!("System block {}", i),
            stability: PromptStability::Stable,
            cache_breakpoint: true,
        });
    }

    let request = ProviderTurnRequest {
        dispatch_guard: None,
        provider_session_id: None,
        continuation_scope_id: None,
        prompt_frame: ProviderPromptFrame {
            system_prompt: "System prompt".to_string(),
            system_blocks,
            context_blocks: vec![],
            cache: None,
        },
        conversation: vec![],
        tools: vec![],
        native_web_search: None,
        response_format: None,
    };

    let request_payload = anthropic_request_payload_for_test(&request);
    let breakpoints = collect_cache_breakpoints(
        &request,
        &request.conversation,
        None,
        &request_payload,
        AnthropicCacheStrategy::MessagesNative,
    );

    // Should be bounded by MAX_BREAKPOINTS (10)
    assert!(
        breakpoints.len() <= 10,
        "cache_breakpoints should be bounded to 10 items"
    );
}

#[test]
fn anthropic_request_payload_lowers_json_schema_response_format_as_forced_tool() {
    let mut request = ProviderTurnRequest::plain(
        "system",
        vec![ConversationMessage::UserText("return json".into())],
        vec![],
    );
    request.response_format = Some(ProviderResponseFormatRequest::JsonSchema(
        crate::provider::ProviderJsonSchemaResponseFormat {
            name: "answer_v1".into(),
            strict: true,
            schema: json!({
                "type": "object",
                "required": ["answer"],
                "properties": {
                    "answer": { "type": "string" }
                }
            }),
        },
    ));

    let payload = anthropic_request_payload_for_test(&request);

    assert_eq!(
        payload["tools"][0]["name"],
        json!("structured_response_answer_v1")
    );
    assert_eq!(payload["tools"][0]["strict"], json!(true));
    assert_eq!(
        payload["tools"][0]["input_schema"]["properties"]["answer"]["type"],
        json!("string")
    );
    assert_eq!(
        payload["tool_choice"],
        json!({ "type": "tool", "name": "structured_response_answer_v1" })
    );

    let diagnostics = response_format_diagnostics(&request)
        .expect("response format diagnostics should be recorded");

    assert!(diagnostics.requested);
    assert!(diagnostics.lowered);
    assert_eq!(diagnostics.format_type, "json_schema");
    assert_eq!(diagnostics.schema_name.as_deref(), Some("answer_v1"));
    assert!(diagnostics.fallback_reason.is_none());
}

#[test]
fn api_response_block_converts_forced_response_format_tool_input_to_text_json() {
    let block = ApiResponseBlock {
        kind: "tool_use".to_string(),
        text: None,
        thinking: None,
        signature: None,
        data: None,
        id: Some("toolu_1".to_string()),
        name: Some("structured_response_answer_v1".to_string()),
        input: Some(json!({ "answer": "ok" })),
        ..Default::default()
    };

    let model_block = api_response_block_to_model(block, Some("structured_response_answer_v1"))
        .expect("forced response format tool input should become text");

    match model_block {
        ModelBlock::Text { text } => assert_eq!(text, r#"{"answer":"ok"}"#),
        other => panic!("unexpected block: {other:?}"),
    }
}

#[test]
fn reasoning_effort_to_thinking_budget_cases() {
    struct Case {
        case: &'static str,
        effort: Option<&'static str>,
        max_output_tokens: u32,
        expected: Option<(u32,)>,
    }
    let cases = [
        Case {
            case: "absent effort stays disabled",
            effort: None,
            max_output_tokens: 16384,
            expected: None,
        },
        Case {
            case: "low maps to ~10% of 16384",
            effort: Some("low"),
            max_output_tokens: 16384,
            expected: Some((1638,)),
        },
        Case {
            case: "medium maps to ~25% of 16384",
            effort: Some("medium"),
            max_output_tokens: 16384,
            expected: Some((4096,)),
        },
        Case {
            case: "high maps to ~50% of 16384",
            effort: Some("high"),
            max_output_tokens: 16384,
            expected: Some((8192,)),
        },
        Case {
            case: "xhigh maps to ~80% of 16384",
            effort: Some("xhigh"),
            max_output_tokens: 16384,
            expected: Some((13107,)),
        },
        Case {
            case: "effort matching is case-insensitive",
            effort: Some("HIGH"),
            max_output_tokens: 16384,
            expected: Some((8192,)),
        },
        Case {
            case: "unknown effort defaults to medium",
            effort: Some("bogus"),
            max_output_tokens: 16384,
            expected: Some((4096,)),
        },
        Case {
            case: "budget clamps up to the 1024 minimum",
            effort: Some("low"),
            max_output_tokens: 4096,
            expected: Some((1024,)),
        },
        Case {
            case: "budget caps below max_output_tokens",
            effort: Some("xhigh"),
            max_output_tokens: 2048,
            expected: Some((1638,)),
        },
        Case {
            case: "too-small max_output_tokens skips thinking",
            effort: Some("high"),
            max_output_tokens: 1024,
            expected: None,
        },
    ];
    for case in cases {
        let thinking = reasoning_effort_to_thinking(case.effort, case.max_output_tokens);
        match (thinking, case.expected) {
            (None, None) => {}
            (Some(thinking), Some((expected_budget,))) => {
                assert_eq!(thinking.kind, "enabled", "case: {}", case.case);
                assert_eq!(
                    thinking.budget_tokens, expected_budget,
                    "case: {}",
                    case.case
                );
            }
            (actual, expected) => panic!(
                "case: {}: expected {:?}, got {:?}",
                case.case, expected, actual
            ),
        }
    }
}

#[test]
fn fable_52_rejects_forced_response_format_without_affecting_other_routes() {
    let mut request = ProviderTurnRequest::plain(
        "system",
        vec![ConversationMessage::UserText("return json".into())],
        vec![],
    );
    assert!(anthropic_response_format_tool_choice_for_model(
        &request,
        "anthropic",
        "claude-fable-5-2",
    )
    .unwrap()
    .is_none());
    request.response_format = Some(ProviderResponseFormatRequest::JsonSchema(
        crate::provider::ProviderJsonSchemaResponseFormat {
            name: "answer_v1".into(),
            strict: true,
            schema: json!({"type": "object", "properties": {"answer": {"type": "string"}}}),
        },
    ));
    let error =
        anthropic_response_format_tool_choice_for_model(&request, "anthropic", "claude-fable-5-2")
            .unwrap_err();
    assert!(error.to_string().contains("does not support forced-tool"));
    for (provider, model) in [
        ("opencode-go", "claude-fable-5-2"),
        ("anthropic", "claude-fable-5"),
        ("anthropic", "claude-fable-5-2-other"),
    ] {
        assert_eq!(
            anthropic_response_format_tool_choice_for_model(&request, provider, model).unwrap(),
            anthropic_response_format_tool_choice(&request),
        );
    }
}

#[test]
fn fable_52_prompt_cache_omits_unsupported_temperature() {
    assert_eq!(
        anthropic_cache_temperature(
            "anthropic",
            "claude-fable-5-2",
            AnthropicCacheStrategy::ClaudeCodePromptCache,
            true,
        ),
        None
    );
    for (provider, model) in [
        ("opencode-go", "claude-fable-5-2"),
        ("anthropic", "claude-fable-5"),
        ("anthropic", "claude-fable-5-2-other"),
    ] {
        assert_eq!(
            anthropic_cache_temperature(
                provider,
                model,
                AnthropicCacheStrategy::ClaudeCodePromptCache,
                true,
            ),
            Some(1.0)
        );
        assert_eq!(
            anthropic_cache_temperature(
                provider,
                model,
                AnthropicCacheStrategy::ClaudeCodePromptCache,
                false,
            ),
            None
        );
    }
}

#[test]
fn anthropic_reasoning_controls_provider_model_routing_cases() {
    // case: fable-5-2 passes exact effort via output_config with no thinking budget.
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        let (thinking, output_config) = anthropic_reasoning_controls(
            "anthropic",
            "claude-fable-5-2",
            true,
            Some(effort),
            16_384,
        )
        .unwrap();
        assert!(thinking.is_none());
        assert_eq!(
            serde_json::to_value(output_config).unwrap(),
            json!({"effort": effort})
        );
    }
    let (thinking, output_config) =
        anthropic_reasoning_controls("anthropic", "claude-fable-5-2", true, None, 16_384).unwrap();
    assert!(thinking.is_none());
    assert!(output_config.is_none());
    for effort in ["none", "off", "disabled", "minimal", "unknown"] {
        assert!(anthropic_reasoning_controls(
            "anthropic",
            "claude-fable-5-2",
            true,
            Some(effort),
            16_384,
        )
        .is_err());
    }
    for (provider, model) in [
        ("opencode-go", "claude-fable-5-2"),
        ("anthropic", "claude-fable-5"),
        ("anthropic", "claude-fable-5-2-other"),
    ] {
        let (thinking, output_config) =
            anthropic_reasoning_controls(provider, model, true, Some("high"), 16_384).unwrap();
        assert!(thinking.is_some());
        assert!(output_config.is_none());
    }

    // case: deepseek-anthropic reasoning uses output_config effort only, while
    // plain anthropic models keep the manual thinking budget.
    let (thinking, output_config) =
        anthropic_reasoning_controls("deepseek", "deepseek-v4-pro", true, Some("high"), 16384)
            .unwrap();
    assert!(thinking.is_none());
    assert_eq!(
        serde_json::to_value(output_config).unwrap(),
        json!({ "effort": "high" })
    );
    let (thinking, output_config) =
        anthropic_reasoning_controls("deepseek", "deepseek-v4-pro", true, None, 16384).unwrap();
    assert!(thinking.is_none());
    assert!(output_config.is_none());
    let (thinking, output_config) =
        anthropic_reasoning_controls("anthropic", "claude-sonnet-4-6", true, Some("high"), 16384)
            .unwrap();
    assert_eq!(thinking.unwrap().budget_tokens, 8192);
    assert!(output_config.is_none());

    // case: dashscope qwen4-max maps effort levels without a manual budget.
    for (model, effort, expected) in [
        ("qwen4-max", "low", "low"),
        ("qwen4-max", "medium", "high"),
        ("qwen4-max", "high", "high"),
        ("qwen4-max", "xhigh", "xhigh"),
        ("qwen4-max", "max", "xhigh"),
    ] {
        let (thinking, output_config) =
            anthropic_reasoning_controls("dashscope", model, true, Some(effort), 8192).unwrap();
        assert!(thinking.is_none(), "{model}/{effort}");
        assert_eq!(
            serde_json::to_value(output_config).unwrap(),
            json!({"effort": expected}),
            "{model}/{effort}"
        );
    }
    for model in ["qwen4-max"] {
        let (thinking, output_config) =
            anthropic_reasoning_controls("dashscope", model, true, None, 8192).unwrap();
        assert!(thinking.is_none());
        assert!(output_config.is_none());
        for effort in ["none", "minimal", "no_think", "unknown"] {
            assert!(
                anthropic_reasoning_controls("dashscope", model, true, Some(effort), 8192).is_err(),
                "{model}/{effort}"
            );
        }
    }
    for (provider, model) in [
        ("dashscope", "qwen3.8-max"),
        ("dashscope", "qwen4-max-unknown"),
        ("dashscope", "qwen4-max-preview-unknown"),
        ("anthropic", "qwen4-max"),
        ("opencode-go", "qwen4-max"),
    ] {
        let (thinking, output_config) =
            anthropic_reasoning_controls(provider, model, true, Some("high"), 8192).unwrap();
        assert!(thinking.is_some(), "{provider}/{model}");
        assert!(output_config.is_none());
    }

    // case: dashscope kimi-k3.1-pro sends model-specific output_config effort.
    for effort in ["low", "medium", "high", "max"] {
        let (thinking, output_config) =
            anthropic_reasoning_controls("dashscope", "kimi-k3.1-pro", true, Some(effort), 16_384)
                .unwrap();
        assert!(thinking.is_none());
        assert_eq!(
            serde_json::to_value(output_config).unwrap(),
            json!({"effort": effort})
        );
    }
    let (thinking, output_config) =
        anthropic_reasoning_controls("dashscope", "kimi-k3.1-pro", true, None, 16_384).unwrap();
    assert!(thinking.is_none());
    assert!(output_config.is_none());
    for effort in ["none", "no_think", "xhigh", "unknown"] {
        assert!(
            anthropic_reasoning_controls("dashscope", "kimi-k3.1-pro", true, Some(effort), 16_384,)
                .is_err(),
            "{effort}"
        );
    }
    for (provider, model) in [
        ("dashscope", "kimi-k3"),
        ("dashscope", "kimi-k3.1-pro-unknown"),
        ("moonshot", "kimi-k3.1-pro"),
        ("tencent-tokenhub", "kimi-k3.1-pro"),
    ] {
        let (thinking, output_config) =
            anthropic_reasoning_controls(provider, model, true, Some("high"), 16_384).unwrap();
        assert!(thinking.is_some());
        assert!(output_config.is_none());
    }

    // MiniMax models send exact effort without budget tokens.
    for provider in ["minimax", "minimax-cn"] {
        for model in [
            "MiniMax-M3.1-Flash-Preview",
            "MiniMax-M3.1-Flash",
            "MiniMax-M4",
            "MiniMax-M4-Highspeed",
            "DeepSeek-Flash",
        ] {
            for effort in ["low", "medium", "high", "xhigh", "max"] {
                let (thinking, output_config) =
                    anthropic_reasoning_controls(provider, model, true, Some(effort), 1024)
                        .unwrap();
                assert!(thinking.is_none());
                assert_eq!(
                    serde_json::to_value(output_config).unwrap(),
                    json!({ "effort": effort })
                );
            }
            let (thinking, output_config) =
                anthropic_reasoning_controls(provider, model, true, None, 16384).unwrap();
            assert!(thinking.is_none());
            assert!(output_config.is_none());
            for effort in ["none", "off", "disabled", "minimal", "unknown"] {
                if model == "DeepSeek-Flash" && effort == "none" {
                    let (thinking, config) =
                        anthropic_reasoning_controls(provider, model, true, Some(effort), 16384)
                            .unwrap();
                    assert!(thinking.is_none());
                    assert_eq!(
                        serde_json::to_value(config).unwrap(),
                        json!({"effort": "none"})
                    );
                    continue;
                }
                assert!(
                    anthropic_reasoning_controls(provider, model, true, Some(effort), 16384,)
                        .is_err()
                );
            }
        }
    }

    // case: the MiniMax M3.1 route is provider- and exact-model-scoped.
    for provider in ["minimax", "minimax-cn"] {
        for model in ["MiniMax-M3", "MiniMax-M2.7", "MiniMax-M3.1-Flash-other"] {
            let (thinking, output_config) =
                anthropic_reasoning_controls(provider, model, true, Some("high"), 16384).unwrap();
            assert_eq!(thinking.unwrap().budget_tokens, 8192);
            assert!(output_config.is_none());
        }
    }
    for provider in ["anthropic", "zai", "minimax-proxy"] {
        for model in ["MiniMax-M3.1-Flash-Preview", "MiniMax-M3.1-Flash"] {
            let (thinking, output_config) =
                anthropic_reasoning_controls(provider, model, true, Some("high"), 16384).unwrap();
            assert_eq!(thinking.unwrap().budget_tokens, 8192);
            assert!(output_config.is_none());
        }
    }
}

#[test]
fn api_response_block_provider_tool_result_preserves_structured_content() {
    let block = ApiResponseBlock {
        kind: "web_search_tool_result".to_string(),
        tool_use_id: Some("srv_001".to_string()),
        content: Some(json!([{
            "type": "web_search_result",
            "url": "https://example.com/rust",
            "title": "Rust"
        }])),
        extra: [("provider_extension".to_string(), json!("kept"))]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let model = api_response_block_to_model(block, None);
    match model {
        Some(ModelBlock::ProviderToolResult {
            tool_use_id,
            content,
            provider_data,
            ..
        }) => {
            assert_eq!(tool_use_id.as_deref(), Some("srv_001"));
            assert_eq!(content[0]["type"], json!("web_search_result"));
            let provider_data = provider_data.expect("raw provider block should be preserved");
            assert_eq!(provider_data.format, ANTHROPIC_PROVIDER_BLOCK_FORMAT);
            assert_eq!(
                provider_data.payload["type"],
                json!("web_search_tool_result")
            );
            assert_eq!(provider_data.payload["provider_extension"], json!("kept"));
        }
        other => panic!("unexpected block: {other:?}"),
    }
}

#[test]
fn api_response_block_server_tool_use_preserves_structured_input() {
    let block = ApiResponseBlock {
        kind: "server_tool_use".to_string(),
        id: Some("srv_search_1".to_string()),
        name: Some("web_search".to_string()),
        input: Some(json!({"query": "rust async"})),
        extra: [("provider_extension".to_string(), json!({"version": 2}))]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let model = api_response_block_to_model(block, None);
    match model {
        Some(ModelBlock::ProviderToolUse {
            id,
            name,
            input,
            provider_data,
            ..
        }) => {
            assert_eq!(id, "srv_search_1");
            assert_eq!(name, "web_search");
            assert_eq!(input, json!({"query": "rust async"}));
            assert_eq!(
                provider_data
                    .expect("raw provider block should be preserved")
                    .payload["provider_extension"]["version"],
                json!(2)
            );
        }
        other => panic!("unexpected block: {other:?}"),
    }
}

#[test]
fn provider_tool_blocks_round_trip_through_anthropic_assistant_history() {
    let raw_use = json!({
        "type": "server_tool_use",
        "id": "srv_search_1",
        "name": "web_search",
        "input": {"query": "rust async"},
        "provider_extension": {"version": 2}
    });
    let raw_result = json!({
        "type": "web_search_tool_result",
        "tool_use_id": "srv_search_1",
        "content": [{
            "type": "web_search_result",
            "url": "https://example.com/rust",
            "title": "Rust"
        }]
    });
    let message = ConversationMessage::AssistantBlocks(vec![
        ModelBlock::ProviderToolUse {
            id: "srv_search_1".to_string(),
            name: "web_search".to_string(),
            input: json!({"query": "rust async"}),
            status: None,
            provider_data: Some(ProviderBlockData {
                format: ANTHROPIC_PROVIDER_BLOCK_FORMAT.to_string(),
                payload: raw_use.clone(),
            }),
        },
        ModelBlock::ProviderToolResult {
            tool_use_id: Some("srv_search_1".to_string()),
            content: raw_result["content"].clone(),
            is_error: false,
            status: None,
            provider_data: Some(ProviderBlockData {
                format: ANTHROPIC_PROVIDER_BLOCK_FORMAT.to_string(),
                payload: raw_result.clone(),
            }),
        },
    ]);

    let encoded = conversation_message_to_api(&message, None, true);
    assert_eq!(encoded.content, json!([raw_use, raw_result]));
}

#[test]
fn strips_zai_redundant_provider_tool_display_text() {
    let mut blocks = vec![
        ApiResponseBlock {
            kind: "text".to_string(),
            text: Some(
                "**🌐 Z.ai Built-in Tool: web_search_prime**\n\n\
                     **Input:**\n```json\n\
                     {\"content_size\":\"medium\",\"search_query\":\"rust async\"}\n\
                     ```\n*Executing on server...*\n"
                    .to_string(),
            ),
            ..Default::default()
        },
        ApiResponseBlock {
            kind: "server_tool_use".to_string(),
            id: Some("call_1".to_string()),
            name: Some("web_search_prime".to_string()),
            input: Some(json!({
                "content_size": "medium",
                "search_query": "rust async"
            })),
            ..Default::default()
        },
        ApiResponseBlock {
            kind: "text".to_string(),
            text: Some(
                "**Output:**\n**web_search_prime_result_summary:** [{\"title\":\"Rust\"}]"
                    .to_string(),
            ),
            ..Default::default()
        },
        ApiResponseBlock {
            kind: "tool_result".to_string(),
            tool_use_id: Some("call_1".to_string()),
            content: Some(json!([[{"title": "Rust"}]])),
            ..Default::default()
        },
        ApiResponseBlock {
            kind: "text".to_string(),
            text: Some("Rust uses async/await.".to_string()),
            ..Default::default()
        },
    ];

    strip_zai_redundant_provider_tool_text(&mut blocks);

    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0].kind, "server_tool_use");
    assert_eq!(blocks[1].kind, "tool_result");
    assert_eq!(blocks[2].text.as_deref(), Some("Rust uses async/await."));
}

#[test]
fn preserves_zai_like_text_without_matching_structured_sequence() {
    let mut blocks = vec![
        ApiResponseBlock {
            kind: "text".to_string(),
            text: Some(
                "**🌐 Z.ai Built-in Tool: web_search_prime**\n\n\
                     **Input:**\n```json\n{\"search_query\":\"displayed\"}\n```\n\
                     *Executing on server...*\n"
                    .to_string(),
            ),
            ..Default::default()
        },
        ApiResponseBlock {
            kind: "server_tool_use".to_string(),
            id: Some("call_1".to_string()),
            name: Some("web_search_prime".to_string()),
            input: Some(json!({"search_query": "actual"})),
            ..Default::default()
        },
        ApiResponseBlock {
            kind: "text".to_string(),
            text: Some("**Output:**\n**web_search_prime_result_summary:** []".to_string()),
            ..Default::default()
        },
        ApiResponseBlock {
            kind: "tool_result".to_string(),
            tool_use_id: Some("call_1".to_string()),
            content: Some(json!([])),
            ..Default::default()
        },
    ];

    strip_zai_redundant_provider_tool_text(&mut blocks);

    assert_eq!(blocks.len(), 4);
}

#[test]
fn warn_unsupported_silent_for_server_tool_blocks() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tracing_subscriber::{layer::SubscriberExt, Layer, Registry};

    struct WarningCounter(Arc<AtomicUsize>);

    impl Layer<Registry> for WarningCounter {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, Registry>,
        ) {
            if event.metadata().level() == &tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let warnings = Arc::new(AtomicUsize::new(0));
    let subscriber = Registry::default().with(WarningCounter(warnings.clone()));
    tracing::subscriber::with_default(subscriber, || {
        for kind in ["server_tool_use", "tool_result"] {
            let block = ApiResponseBlock {
                kind: kind.to_string(),
                ..Default::default()
            };
            warn_unsupported_anthropic_response_block(&block, "test", "model", 0, None, false);
            assert_eq!(
                warnings.load(Ordering::Relaxed),
                0,
                "{kind} should not warn"
            );
        }

        let block = ApiResponseBlock {
            kind: "unknown_block".to_string(),
            ..Default::default()
        };
        warn_unsupported_anthropic_response_block(&block, "test", "model", 0, None, false);
        assert_eq!(
            warnings.load(Ordering::Relaxed),
            1,
            "an unsupported block must warn, proving the observer is active"
        );
    });
}

#[test]
fn parse_sse_error_event_cases() {
    struct Case {
        case: &'static str,
        raw: &'static [u8],
        expected_error: Option<(&'static str, &'static str)>,
        expect_parse_failure: bool,
    }
    // DashScope sends non-standard error events: `message` is a string,
    // wrapped in an SSE `event: error` line instead of the Anthropic
    // `{"type":"error","error":{...}}` shape. A non-error event with a
    // string `message` still fails, because the fallback only applies when
    // the SSE event type is "error".
    let cases = [
        Case {
            case: "dashscope string-message error parses via fallback",
            raw: b"event: error\ndata: {\"request_id\":\"req_1\",\"code\":\"InvalidParameter\",\"message\":\"Inference engine abort\"}",
            expected_error: Some(("InvalidParameter", "Inference engine abort")),
            expect_parse_failure: false,
        },
        Case {
            case: "standard anthropic error event parses normally",
            raw: b"data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}",
            expected_error: Some(("overloaded_error", "Overloaded")),
            expect_parse_failure: false,
        },
        Case {
            case: "non-error event with string message still fails",
            raw: b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":\"oops\"}",
            expected_error: None,
            expect_parse_failure: true,
        },
    ];
    for case in cases {
        let result = parse_sse_event(case.raw);
        if case.expect_parse_failure {
            assert!(
                result.is_err(),
                "case: {}: non-error event with string message should still fail",
                case.case
            );
            continue;
        }
        let event = result
            .expect("parse should succeed")
            .unwrap_or_else(|| panic!("case: {}: should produce an event", case.case));
        assert_eq!(event.kind, "error", "case: {}", case.case);
        let (expected_kind, expected_message) = case
            .expected_error
            .unwrap_or_else(|| panic!("case: {}: error expected", case.case));
        let error = event
            .error
            .unwrap_or_else(|| panic!("case: {}: error field should be populated", case.case));
        assert_eq!(
            error.kind.as_deref(),
            Some(expected_kind),
            "case: {}",
            case.case
        );
        assert_eq!(
            error.message.as_deref(),
            Some(expected_message),
            "case: {}",
            case.case
        );
    }
}

#[test]
fn sse_accumulator_classifies_dashscope_error_as_retryable() {
    // End-to-end: DashScope error event should flow through SseParser,
    // then AnthropicStreamAccumulator::apply, and be classified as
    // ServerError + Retryable (not InvalidResponse + FailFast).
    let sse = b"event: error\ndata: {\"code\":\"InvalidParameter\",\"message\":\"Inference engine abort\"}\n\n";
    let mut parser = SseParser::default();
    let events = parser.push(sse).expect("push should succeed");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "error");

    let mut acc = AnthropicStreamAccumulator::default();
    let err = acc
        .apply(
            events.into_iter().next().unwrap(),
            "test-model",
            "test-url",
            None,
        )
        .expect_err("error event should fail the accumulator");
    let classification = crate::provider::retry::classify_provider_error(&err);
    assert_eq!(
        classification.kind,
        ProviderFailureKind::ServerError,
        "DashScope error should be ServerError, not InvalidResponse"
    );
    assert_eq!(
        classification.disposition,
        RetryDisposition::Retryable,
        "DashScope error should be Retryable, not FailFast"
    );
}
