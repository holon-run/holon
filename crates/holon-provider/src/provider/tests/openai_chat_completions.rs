//! OpenAI Chat Completions conversion, streaming, and error classification tests.

use super::support::*;
use super::*;
use crate::provider::provider_transport_diagnostics;
use crate::provider::retry::{classify_provider_error, ProviderFailureKind, RetryDisposition};
use crate::provider::transports::{
    build_chat_completion_messages, send_chat_completion_stream_request,
};
use serde_json::json;

#[test]
fn build_chat_completion_messages_conversation_shape_cases() {
    let system_prompt = "You are a helpful assistant.";
    let user = |text: &str| ConversationMessage::UserText(text.to_string());
    let assistant_text = |text: &str| {
        ConversationMessage::AssistantBlocks(vec![ModelBlock::Text {
            text: text.to_string(),
        }])
    };
    let assistant_tool_calls = |calls: &[(&str, &str, &serde_json::Value)]| {
        ConversationMessage::AssistantBlocks(
            calls
                .iter()
                .map(|&(id, name, input)| ModelBlock::ToolUse {
                    id: id.to_string(),
                    name: name.to_string(),
                    input: input.clone(),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                })
                .collect(),
        )
    };
    let tool_results = |results: &[(&str, &str)]| {
        ConversationMessage::UserToolResults(
            results
                .iter()
                .map(|&(tool_use_id, content)| ToolResultBlock {
                    tool_use_id: tool_use_id.to_string(),
                    content: content.to_string(),
                    is_error: false,
                    error: None,
                })
                .collect(),
        )
    };
    let complex_input = json!({
        "nested": {
            "array": [1, 2, 3],
            "object": {"key": "value"},
            "string": "test",
            "number": 42,
            "boolean": true
        }
    });
    let complex_arguments = serde_json::to_string(&complex_input).unwrap();

    for (case, conversation, expected) in [
        (
            "text_conversation",
            vec![
                user("Hello!"),
                assistant_text("Hi there!"),
                user("How are you?"),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "Hello!"},
                {"role": "assistant", "content": "Hi there!"},
                {"role": "user", "content": "How are you?"},
            ]),
        ),
        (
            "assistant_text_only",
            vec![user("Hello"), assistant_text("Hi there!")],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi there!"},
            ]),
        ),
        (
            "multiple_assistant_messages",
            vec![
                user("First question"),
                assistant_text("First answer"),
                user("Second question"),
                assistant_text("Second answer"),
                user("Third question"),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "First question"},
                {"role": "assistant", "content": "First answer"},
                {"role": "user", "content": "Second question"},
                {"role": "assistant", "content": "Second answer"},
                {"role": "user", "content": "Third question"},
            ]),
        ),
        (
            "assistant_text_with_tool_calls",
            vec![
                user("What time is it?"),
                ConversationMessage::AssistantBlocks(vec![
                    ModelBlock::Text {
                        text: "Let me check.".to_string(),
                    },
                    ModelBlock::ToolUse {
                        id: "call_123".to_string(),
                        name: "get_current_time".to_string(),
                        input: json!({}),
                        kind: crate::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    },
                ]),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "What time is it?"},
                {
                    "role": "assistant",
                    "content": "Let me check.",
                    "tool_calls": [
                        {
                            "id": "call_123",
                            "type": "function",
                            "function": {"name": "get_current_time", "arguments": "{}"}
                        }
                    ]
                },
            ]),
        ),
        (
            "multiple_tool_calls",
            vec![
                user("Search for recent news and weather"),
                assistant_tool_calls(&[
                    ("call_1", "search_news", &json!({"query": "recent"})),
                    ("call_2", "get_weather", &json!({"location": "Paris"})),
                ]),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "Search for recent news and weather"},
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "search_news", "arguments": "{\"query\":\"recent\"}"}
                        },
                        {
                            "id": "call_2",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"location\":\"Paris\"}"}
                        }
                    ]
                },
            ]),
        ),
        (
            "tool_result_follows_tool_call",
            vec![
                user("What time is it?"),
                assistant_tool_calls(&[("call_time", "get_current_time", &json!({}))]),
                tool_results(&[("call_time", "10:30 AM")]),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "What time is it?"},
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_time",
                            "type": "function",
                            "function": {"name": "get_current_time", "arguments": "{}"}
                        }
                    ]
                },
                {"role": "tool", "content": "10:30 AM", "tool_call_id": "call_time"},
            ]),
        ),
        (
            "multiple_tool_results",
            vec![
                user("Search for news and weather"),
                assistant_tool_calls(&[
                    ("call_1", "search_news", &json!({"query": "test"})),
                    ("call_2", "get_weather", &json!({"location": "Paris"})),
                ]),
                tool_results(&[("call_1", "Found 5 articles"), ("call_2", "Sunny, 25°C")]),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "Search for news and weather"},
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "search_news", "arguments": "{\"query\":\"test\"}"}
                        },
                        {
                            "id": "call_2",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"location\":\"Paris\"}"}
                        }
                    ]
                },
                {"role": "tool", "content": "Found 5 articles", "tool_call_id": "call_1"},
                {"role": "tool", "content": "Sunny, 25°C", "tool_call_id": "call_2"},
            ]),
        ),
        (
            "multi_turn_conversation_with_tools",
            vec![
                user("What's 2+2?"),
                assistant_tool_calls(&[("call_calc", "calculator", &json!({"expression": "2+2"}))]),
                tool_results(&[("call_calc", "4")]),
                assistant_text("The answer is 4."),
                user("What about 3+3?"),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "What's 2+2?"},
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_calc",
                            "type": "function",
                            "function": {"name": "calculator", "arguments": "{\"expression\":\"2+2\"}"}
                        }
                    ]
                },
                {"role": "tool", "content": "4", "tool_call_id": "call_calc"},
                {"role": "assistant", "content": "The answer is 4."},
                {"role": "user", "content": "What about 3+3?"},
            ]),
        ),
        (
            "mixed_tool_and_text_messages",
            vec![
                user("Use a tool"),
                ConversationMessage::AssistantBlocks(vec![
                    ModelBlock::Text {
                        text: "I'll use the tool.".to_string(),
                    },
                    ModelBlock::ToolUse {
                        id: "call_123".to_string(),
                        name: "test_tool".to_string(),
                        input: json!({"param": "value"}),
                        kind: crate::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    },
                ]),
                tool_results(&[("call_123", "Tool result")]),
                assistant_text("Final response"),
            ],
            json!([
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "Use a tool"},
                {
                    "role": "assistant",
                    "content": "I'll use the tool.",
                    "tool_calls": [
                        {
                            "id": "call_123",
                            "type": "function",
                            "function": {"name": "test_tool", "arguments": "{\"param\":\"value\"}"}
                        }
                    ]
                },
                {"role": "tool", "content": "Tool result", "tool_call_id": "call_123"},
                {"role": "assistant", "content": "Final response"},
            ]),
        ),
        (
            "tool_call_with_complex_arguments",
            vec![ConversationMessage::AssistantBlocks(vec![
                ModelBlock::ToolUse {
                    id: "call_complex".to_string(),
                    name: "complex_tool".to_string(),
                    input: complex_input.clone(),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ])],
            json!([
                {"role": "system", "content": system_prompt},
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_complex",
                            "type": "function",
                            "function": {"name": "complex_tool", "arguments": complex_arguments}
                        }
                    ]
                },
            ]),
        ),
    ] {
        let messages = build_chat_completion_messages(system_prompt, &conversation)
            .unwrap_or_else(|error| panic!("case={case}: {error}"));
        assert_eq!(
            serde_json::Value::Array(messages),
            expected,
            "case={case}: unexpected message shape"
        );
    }
}

#[test]
fn build_chat_completion_messages_content_fidelity_cases() {
    let system_prompt = "You are a helpful assistant.";
    for (case, user_text, expected_len) in [
        ("empty_conversation", None, 1),
        ("very_long_text", Some("A".repeat(10_000)), 2),
        (
            "special_characters",
            Some("Test with special chars: \n\t\r\"'\\<>{}[]|&;#$%^*".to_string()),
            2,
        ),
        ("unicode_emoji", Some("Hello 👋 🌍 🚀 💻 🎉".to_string()), 2),
    ] {
        let conversation = match &user_text {
            Some(text) => vec![ConversationMessage::UserText(text.clone())],
            None => Vec::new(),
        };
        let messages = build_chat_completion_messages(system_prompt, &conversation)
            .unwrap_or_else(|error| panic!("case={case}: {error}"));
        assert_eq!(messages.len(), expected_len, "case={case}");
        if let Some(text) = user_text.as_deref() {
            assert_eq!(
                messages[1]["content"].as_str(),
                Some(text),
                "case={case}: user text must pass through unchanged"
            );
        }
    }
}

#[tokio::test]
async fn chat_output_truncation_does_not_capture_raw_arguments_in_http_trace() {
    use crate::provider::http_trace::ProviderHttpTrace;
    use crate::provider::retry::ProviderTransportError;
    use crate::provider::transports::openai::chat::send_chat_completion_request;
    use axum::{routing::post, Json, Router};

    let args = format!(
        "{{\"value\":\"PRIVATE_SENTINEL{}PRIVATE_TAIL",
        "界".repeat(900)
    );
    let response = json!({"choices": [{
        "finish_reason": "length",
        "message": {"role": "assistant", "tool_calls": [
            {"id": "test-call", "function": {"name": "lookup", "arguments": args}}
        ]}
    }]});
    let base_url = spawn_test_server(Router::new().route(
        "/chat/completions",
        post(move || {
            let response = response.clone();
            async move { Json(response) }
        }),
    ))
    .await;
    let home = tempfile::tempdir().unwrap();
    let trace = ProviderHttpTrace::all_for_tests(home.path());
    let error = send_chat_completion_request(
        &reqwest::Client::new(),
        format!("{base_url}/chat/completions"),
        json!({"model": "test", "messages": [{"role": "user", "content": "test"}]}),
        vec![],
        crate::provider::transports::test_http_timeouts(),
        Some(&trace),
        Some("truncation-test"),
        None,
    )
    .await
    .unwrap_err();

    let failure = error.downcast_ref::<ProviderTransportError>().unwrap();
    assert_eq!(
        failure.classification.kind,
        ProviderFailureKind::OutputTruncated
    );
    assert_eq!(
        failure.classification.disposition,
        RetryDisposition::Retryable
    );
    assert_eq!(failure.details.len(), 2);
    assert_eq!(failure.details["finish_reason"], "length");
    assert_eq!(failure.details["arguments_bytes"], args.len().to_string());

    let files = std::fs::read_dir(home.path().join(".holon/http-trace/truncation-test"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    let recorded = std::fs::read_to_string(files[0].path()).unwrap();
    let trace_events: Vec<serde_json::Value> = recorded
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(trace_events
        .iter()
        .any(|event| event["type"] == "response_headers"));
    assert!(!trace_events
        .iter()
        .any(|event| event["type"] == "response_body"));
    for diagnostic in [format!("{error:#?}"), format!("{error:#}"), recorded] {
        assert!(!diagnostic.contains("PRIVATE_SENTINEL"));
        assert!(!diagnostic.contains("PRIVATE_TAIL"));
        assert!(!diagnostic.contains("EOF while parsing"));
    }
}

#[test]
fn parse_chat_completion_response_blocks_and_usage_cases() {
    use crate::provider::transports::parse_chat_completion_response;

    for (case, response, expected_text, expected_tool_uses, usage, stop_reason, response_id) in [
        (
            "text_with_tool_calls",
            json!({
                "id": "chatcmpl-abc123",
                "object": "chat.completion",
                "created": 1234567890,
                "model": "gpt-4",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "I'll help you with that.",
                        "tool_calls": [
                            {
                                "id": "call_1",
                                "type": "function",
                                "function": {
                                    "name": "search",
                                    "arguments": "{\"query\":\"test\"}"
                                }
                            }
                        ]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {
                    "prompt_tokens": 10,
                    "completion_tokens": 5,
                    "total_tokens": 15
                }
            }),
            Some("I'll help you with that."),
            &[("call_1", "search", json!({"query": "test"}))],
            (10u64, 5u64),
            Some("tool_calls"),
            Some("chatcmpl-abc123"),
        ),
        (
            "empty_arguments_become_empty_object",
            json!({
                "id": "chatcmpl-empty-args",
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "tool_calls": [{
                            "id": "call_noargs",
                            "type": "function",
                            "function": {
                                "name": "get_status",
                                "arguments": ""
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {
                    "prompt_tokens": 5,
                    "completion_tokens": 3,
                    "total_tokens": 8
                }
            }),
            None,
            &[("call_noargs", "get_status", json!({}))],
            (5u64, 3u64),
            Some("tool_calls"),
            Some("chatcmpl-empty-args"),
        ),
    ] {
        let parsed = parse_chat_completion_response(response)
            .unwrap_or_else(|error| panic!("case={case}: {error}"));
        assert_eq!(parsed.response.input_tokens, usage.0, "case={case}");
        assert_eq!(parsed.response.output_tokens, usage.1, "case={case}");
        assert_eq!(
            parsed.response.stop_reason.as_deref(),
            stop_reason,
            "case={case}"
        );
        assert_eq!(parsed.response_id.as_deref(), response_id, "case={case}");

        let mut blocks = parsed.response.blocks.iter();
        if let Some(text) = expected_text {
            match blocks.next() {
                Some(ModelBlock::Text { text: actual }) => {
                    assert_eq!(actual, text, "case={case}");
                }
                other => panic!("case={case}: expected text block, got {other:?}"),
            }
        }
        for (id, name, input) in expected_tool_uses {
            match blocks.next() {
                Some(ModelBlock::ToolUse {
                    id: actual_id,
                    name: actual_name,
                    input: actual_input,
                    ..
                }) => {
                    assert_eq!(actual_id, id, "case={case}");
                    assert_eq!(actual_name, name, "case={case}");
                    assert_eq!(actual_input, input, "case={case}");
                }
                other => panic!("case={case}: expected tool use block, got {other:?}"),
            }
        }
        assert!(
            blocks.next().is_none(),
            "case={case}: unexpected extra blocks"
        );
    }
}

#[test]
fn parse_chat_completion_response_empty_content_classification_cases() {
    use crate::provider::transports::parse_chat_completion_response;

    for (case, response, expects_error, expected_usage) in [
        (
            "empty_content_is_retryable",
            json!({
                "id": "chatcmpl-empty",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "" },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 7, "completion_tokens": 0, "total_tokens": 7 }
            }),
            true,
            Some((7u64, 0u64)),
        ),
        (
            "whitespace_content_is_retryable",
            json!({
                "id": "chatcmpl-whitespace",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "   " },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 7, "completion_tokens": 1, "total_tokens": 8 }
            }),
            true,
            None,
        ),
        (
            "length_truncated_empty_content_keeps_passthrough",
            json!({
                "id": "chatcmpl-truncated",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "" },
                    "finish_reason": "length"
                }],
                "usage": { "prompt_tokens": 7, "completion_tokens": 0, "total_tokens": 7 }
            }),
            false,
            None,
        ),
    ] {
        let parsed = parse_chat_completion_response(response);
        if expects_error {
            let error = parsed.expect_err(&format!(
                "case={case}: empty content with finish_reason stop should fail"
            ));
            let classification = classify_provider_error(&error);
            assert_eq!(
                classification.kind,
                ProviderFailureKind::EmptyResponse,
                "case={case}"
            );
            assert_eq!(
                classification.disposition,
                RetryDisposition::Retryable,
                "case={case}"
            );
            if let Some((input, output)) = expected_usage {
                assert_eq!(
                    crate::provider::provider_error_token_usage(&error)
                        .map(|usage| (usage.input_tokens, usage.output_tokens)),
                    Some((input, output)),
                    "case={case}"
                );
            }
        } else {
            let parsed = parsed.expect(&format!(
                "case={case}: length-truncated empty content keeps passthrough"
            ));
            assert!(parsed.response.blocks.is_empty(), "case={case}");
            assert_eq!(
                parsed.response.stop_reason.as_deref(),
                Some("length"),
                "case={case}"
            );
        }
    }
}

#[test]
fn accumulate_chat_completion_stream_events_cases() {
    use crate::provider::transports::accumulate_chat_completion_stream_events;

    let hundred_chunks = (0..100).map(|i| format!("chunk{i}")).collect::<String>();
    for (case, events, expected_content, expected_tool_calls) in [
        (
            "content_delta_events",
            vec![
                json!({"delta": {"content": "Hello"}}),
                json!({"delta": {"content": " world"}}),
                json!({"delta": {"content": "!"}}),
            ],
            "Hello world!",
            &[] as &[(&str, &str, &str)],
        ),
        (
            "tool_call_delta_events",
            vec![
                json!({"delta": {"tool_calls": [{"index": 0, "id": "call_123"}]}}),
                json!({"delta": {"tool_calls": [{"index": 0, "function": {"name": "get_time"}}]}}),
                json!({"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{\"timezone\":\"UTC\"}"}}]}}),
            ],
            "",
            &[("call_123", "get_time", "{\"timezone\":\"UTC\"}")],
        ),
        (
            "mixed_content_and_tool_calls",
            vec![
                json!({"delta": {"content": "Let me check"}}),
                json!({"delta": {"tool_calls": [{"index": 0, "id": "call_456"}]}}),
                json!({"delta": {"tool_calls": [{"index": 0, "function": {"name": "calculate"}}]}}),
                json!({"delta": {"content": " the time"}}),
                json!({"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{\"x\":1}"}}]}}),
            ],
            "Let me check the time",
            &[("call_456", "calculate", "{\"x\":1}")],
        ),
        (
            "multiple_tool_calls",
            vec![
                json!({"delta": {"tool_calls": [{"index": 0, "id": "call_1"}]}}),
                json!({"delta": {"tool_calls": [{"index": 1, "id": "call_2"}]}}),
                json!({"delta": {"tool_calls": [{"index": 0, "function": {"name": "tool_a"}}]}}),
                json!({"delta": {"tool_calls": [{"index": 1, "function": {"name": "tool_b"}}]}}),
                json!({"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{}"}}]}}),
                json!({"delta": {"tool_calls": [{"index": 1, "function": {"arguments": "{}"}}]}}),
            ],
            "",
            &[("call_1", "tool_a", "{}"), ("call_2", "tool_b", "{}")],
        ),
        ("empty_stream", vec![], "", &[]),
        (
            "empty_delta_keeps_empty_content",
            vec![
                json!({"delta": {"content": ""}}),
                json!({"choices": [{"delta": {}}]}),
            ],
            "",
            &[],
        ),
        (
            "large_number_of_events",
            (0..100)
                .map(|i| json!({"delta": {"content": format!("chunk{i}")}}))
                .collect(),
            hundred_chunks.as_str(),
            &[],
        ),
    ] {
        let accumulated = accumulate_chat_completion_stream_events(events)
            .unwrap_or_else(|error| panic!("case={case}: {error}"));
        let message = &accumulated["choices"][0]["message"];
        assert_eq!(
            message["content"].as_str(),
            Some(expected_content),
            "case={case}"
        );
        let actual_tool_calls = message
            .get("tool_calls")
            .and_then(|calls| calls.as_array())
            .map(|calls| {
                calls
                    .iter()
                    .map(|call| {
                        (
                            call["id"].as_str(),
                            call["function"]["name"].as_str(),
                            call["function"]["arguments"].as_str(),
                        )
                    })
                    .collect::<Vec<_>>()
            });
        let expected_tool_calls = (!expected_tool_calls.is_empty()).then(|| {
            expected_tool_calls
                .iter()
                .map(|&(id, name, arguments)| (Some(id), Some(name), Some(arguments)))
                .collect::<Vec<_>>()
        });
        assert_eq!(actual_tool_calls, expected_tool_calls, "case={case}");
    }
}

#[test]
fn build_chat_completion_request_contract_cases() {
    use crate::provider::transports::build_chat_completion_request;

    let weather_tool = ToolSpec {
        name: "get_weather".to_string(),
        description: "Get current weather".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "location": {
                    "type": "string",
                    "description": "City name"
                }
            },
            "required": ["location"]
        }),
        freeform_grammar: None,
    };

    for (
        case,
        tools,
        stream,
        reasoning_effort,
        expected_tool_choice,
        expected_tools_len,
        expected_first_tool,
    ) in [
        (
            "relaxed_function_tools_and_tool_choice_auto",
            vec![weather_tool.clone()],
            false,
            None,
            Some("auto"),
            Some(1),
            Some(("get_weather", "Get current weather")),
        ),
        ("stream_flag_enabled", vec![], true, None, None, None, None),
        (
            "stream_flag_disabled_without_tools",
            vec![],
            false,
            None,
            None,
            None,
            None,
        ),
        (
            "reasoning_effort_forwarded",
            vec![],
            false,
            Some("none"),
            None,
            None,
            None,
        ),
    ] {
        let request = provider_turn_request_with_tools(tools);
        let body = build_chat_completion_request(
            "gpt-5.4",
            1000,
            &request,
            ToolSchemaContract::Relaxed,
            stream,
            reasoning_effort,
            "max_tokens",
        )
        .unwrap_or_else(|error| panic!("case={case}: {error}"));

        assert_eq!(body["stream"], stream, "case={case}");
        assert_eq!(
            body["tool_choice"].as_str(),
            expected_tool_choice,
            "case={case}"
        );
        assert_eq!(
            body["tools"].as_array().map(|tools| tools.len()),
            expected_tools_len,
            "case={case}"
        );
        assert_eq!(
            body["reasoning_effort"].as_str(),
            reasoning_effort,
            "case={case}"
        );
        if let Some((name, description)) = expected_first_tool {
            let tool = &body["tools"][0];
            assert_eq!(tool["type"], "function", "case={case}");
            assert_eq!(tool["function"]["name"], name, "case={case}");
            assert_eq!(tool["function"]["description"], description, "case={case}");
            assert_eq!(tool["function"]["strict"], false, "case={case}");
        }
    }
}

#[test]
fn classify_openai_chat_completion_error_cases() {
    use crate::provider::transports::classify_openai_chat_completion_error;
    use reqwest::StatusCode;

    for (
        case,
        context,
        error,
        status,
        model_ref,
        url,
        expected_kind,
        expected_disposition,
        expected_context_length,
    ) in [
        (
            "rate_limit_with_diagnostics",
            "test context",
            json!({
                "error": {
                    "message": "Rate limit exceeded",
                    "type": "rate_limit_error",
                    "code": "rate_limit_exceeded"
                }
            }),
            StatusCode::TOO_MANY_REQUESTS,
            Some("openai/gpt-test"),
            Some("https://example.com/v1/chat/completions"),
            ProviderFailureKind::RateLimited,
            RetryDisposition::Retryable,
            false,
        ),
        (
            "rate_limit_type_wins_over_deterministic_marker",
            "test context",
            json!({
                "message": "too many tokens per minute",
                "type": "rate_limit_error"
            }),
            StatusCode::TOO_MANY_REQUESTS,
            Some("openai/gpt-test"),
            Some("https://example.com/v1/chat/completions"),
            ProviderFailureKind::RateLimited,
            RetryDisposition::Retryable,
            false,
        ),
        (
            "auth_error",
            "test context",
            json!({
                "error": {
                    "message": "Invalid API key",
                    "type": "invalid_request_error",
                    "code": "invalid_api_key"
                }
            }),
            StatusCode::UNAUTHORIZED,
            None,
            None,
            ProviderFailureKind::AuthError,
            RetryDisposition::FailFast,
            false,
        ),
        (
            "context_length_exceeded",
            "test context",
            json!({
                "error": {
                    "message": "This model's maximum context length is 4097 tokens",
                    "type": "invalid_request_error",
                    "code": "context_length_exceeded"
                }
            }),
            StatusCode::BAD_REQUEST,
            None,
            None,
            ProviderFailureKind::ContractError,
            RetryDisposition::FailFast,
            true,
        ),
        (
            "server_error",
            "test context",
            json!({
                "error": {
                    "message": "Internal server error",
                    "type": "server_error",
                    "code": "server_error"
                }
            }),
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            None,
            ProviderFailureKind::ServerError,
            RetryDisposition::Retryable,
            false,
        ),
        (
            "renderer_error_is_fail_fast",
            "Ollama request failed",
            json!({
                "error": {
                    "message": "no user query found in messages",
                    "type": "server_error",
                    "code": "server_error"
                }
            }),
            StatusCode::INTERNAL_SERVER_ERROR,
            Some("ollama/qwen3.8:latest"),
            Some("http://localhost:11434/v1/chat/completions"),
            ProviderFailureKind::ContractError,
            RetryDisposition::FailFast,
            false,
        ),
        (
            "unknown_error_defaults_to_contract",
            "test context",
            json!({
                "error": {
                    "message": "Unknown error occurred",
                    "type": "unknown_error_type",
                    "code": "unknown_code"
                }
            }),
            StatusCode::BAD_REQUEST,
            None,
            None,
            ProviderFailureKind::ContractError,
            RetryDisposition::FailFast,
            false,
        ),
    ] {
        let error = classify_openai_chat_completion_error(
            context, &error, status, model_ref, url, None, None,
        );
        let classification = classify_provider_error(&error);
        assert_eq!(classification.kind, expected_kind, "case={case}");
        assert_eq!(
            classification.disposition, expected_disposition,
            "case={case}"
        );
        assert_eq!(
            crate::provider::provider_error_is_context_length_exceeded(&error),
            expected_context_length,
            "case={case}"
        );
        let diagnostics = provider_transport_diagnostics(&error)
            .unwrap_or_else(|| panic!("case={case}: missing transport diagnostics"));
        assert_eq!(diagnostics.status, Some(status.as_u16()), "case={case}");
        assert_eq!(diagnostics.model_ref.as_deref(), model_ref, "case={case}");
        assert_eq!(diagnostics.url.as_deref(), url, "case={case}");
    }
}

#[tokio::test]
async fn chat_completion_streaming_preserves_utf8_across_every_http_chunk_boundary() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"中文😀\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_unicode\",\"function\":{\"name\":\"ApplyPatch\",\"arguments\":\"{\\\"path\\\":\\\"目录/文件😀.rs\\\"}\"}}]}}]}\n\n",
        "data: [DONE]\n\n"
    );
    let chunks = body.as_bytes().chunks(1).collect::<Vec<_>>();
    let raw_response = chunked_http_response(&chunks);
    let base_url = spawn_raw_http_server_bytes_sequence(vec![raw_response]).await;
    let parsed = send_chat_completion_stream_request(
        &reqwest::Client::new(),
        format!("{base_url}/v1/chat/completions"),
        json!({ "model": "gpt-test", "stream": true }),
        Vec::new(),
    )
    .await
    .unwrap();

    assert!(matches!(
        &parsed.response.blocks[0],
        ModelBlock::Text { text } if text == "中文😀"
    ));
    assert!(matches!(
        &parsed.response.blocks[1],
        ModelBlock::ToolUse { name, input, .. }
            if name == "ApplyPatch" && *input == json!({"path": "目录/文件😀.rs"})
    ));
}

#[tokio::test]
async fn chat_http_400_normalizes_context_overflow_without_relabeling_other_errors() {
    use crate::provider::transports::openai::chat::send_chat_completion_request;
    use crate::provider::{
        provider_error_is_context_length_exceeded, provider_error_is_http_context_length_exceeded,
    };
    use axum::{http::StatusCode, routing::post, Router};

    for (status, body, overflow) in [
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"context_length_exceeded","message":"request rejected"}}"#,
            true,
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"exceed_context_size_error","code":400,"message":"request rejected"}}"#,
            true,
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","code":"exceed_context_size_error","message":"request rejected"}}"#,
            true,
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","message":"The request exceeds the available context size, try increasing it."}}"#,
            true,
        ),
        (
            StatusCode::BAD_REQUEST,
            "The request exceeds the available context size.",
            true,
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","message":"Invalid tool schema."}}"#,
            false,
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","message":"Invalid setting: available context size."}}"#,
            false,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"type":"rate_limit_error","message":"Context length exceeded while checking rate limits."}}"#,
            false,
        ),
    ] {
        let base_url = spawn_test_server(Router::new().route(
            "/chat/completions",
            post(move || async move { (status, body) }),
        ))
        .await;
        let error = send_chat_completion_request(
            &reqwest::Client::new(),
            format!("{base_url}/chat/completions"),
            json!({"model": "test", "messages": [{"role": "user", "content": "test"}]}),
            vec![],
            crate::provider::transports::test_http_timeouts(),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(
            provider_error_is_context_length_exceeded(&error),
            overflow,
            "{body}"
        );
        assert_eq!(
            provider_error_is_http_context_length_exceeded(&error),
            overflow,
            "{body}"
        );
        let classification = classify_provider_error(&error);
        if status == StatusCode::BAD_REQUEST {
            assert_eq!(classification.kind, ProviderFailureKind::ContractError);
            assert_eq!(classification.disposition, RetryDisposition::FailFast);
        } else {
            assert_eq!(classification.kind, ProviderFailureKind::RateLimited);
            assert_eq!(classification.disposition, RetryDisposition::Retryable);
        }
        assert_eq!(
            provider_transport_diagnostics(&error).and_then(|diag| diag.status),
            Some(status.as_u16())
        );
        assert_eq!(
            provider_transport_diagnostics(&error).and_then(|diag| diag.streaming),
            Some(false)
        );
    }
}

#[tokio::test]
async fn chat_stream_http_400_preserves_streaming_metadata_and_auth_errors() {
    use crate::provider::provider_error_is_http_context_length_exceeded;
    use axum::{http::StatusCode, routing::post, Router};

    for (body, expected_kind) in [
        (
            r#"{"error":{"code":"context_length_exceeded","message":"request rejected"}}"#,
            ProviderFailureKind::ContractError,
        ),
        (
            r#"{"error":{"type":"authentication_error","message":"Request not authenticated; prompt is too long."}}"#,
            ProviderFailureKind::AuthError,
        ),
    ] {
        let base_url = spawn_test_server(Router::new().route(
            "/chat/completions",
            post(move || async move { (StatusCode::BAD_REQUEST, body) }),
        ))
        .await;
        let error = send_chat_completion_stream_request(
            &reqwest::Client::new(),
            format!("{base_url}/chat/completions"),
            json!({"model": "test", "messages": [{"role": "user", "content": "test"}]}),
            vec![],
        )
        .await
        .unwrap_err();
        let classification = classify_provider_error(&error);
        assert_eq!(classification.kind, expected_kind, "{body}");
        assert_eq!(classification.disposition, RetryDisposition::FailFast);
        assert_eq!(
            provider_error_is_http_context_length_exceeded(&error),
            expected_kind == ProviderFailureKind::ContractError,
            "{body}"
        );
        let diagnostics = provider_transport_diagnostics(&error).unwrap();
        assert_eq!(diagnostics.status, Some(400));
        assert_eq!(diagnostics.streaming, Some(true));
    }
}

#[test]
fn build_chat_completion_messages_avoids_four_newlines_for_section_blocks() {
    use crate::provider::PromptContentBlock;
    use holon_domain::PromptStability;

    let blocks = vec![
        PromptContentBlock {
            text: "## agent\nAgent id: default\n\n".into(),
            stability: PromptStability::AgentScoped,
            cache_breakpoint: false,
        },
        PromptContentBlock {
            text: "## context_contract\nInterpret priority.\n\n".into(),
            stability: PromptStability::AgentScoped,
            cache_breakpoint: true,
        },
        PromptContentBlock {
            text: "## current_input\nHello".into(),
            stability: PromptStability::TurnScoped,
            cache_breakpoint: false,
        },
    ];
    let messages = build_chat_completion_messages(
        "## identity\nYou are Holon.",
        &[ConversationMessage::UserBlocks(blocks)],
    )
    .expect("chat completion messages should build");
    let user_content = messages[1]["content"]
        .as_str()
        .expect("user content should be string");
    assert!(!user_content.contains("\n\n\n\n"));
    assert_eq!(
        user_content,
        "## agent\nAgent id: default\n\n## context_contract\nInterpret priority.\n\n## current_input\nHello"
    );

    // Raw blocks without full double-newline separators normalize symmetrically
    // to a double-newline boundary without producing triple or quadruple newlines.
    for (case, first, second) in [
        ("plain_plain", "block one", "block two"),
        ("trailing_single_nl", "block one\n", "block two"),
        ("leading_single_nl", "block one", "\nblock two"),
        ("both_single_nl", "block one\n", "\nblock two"),
        ("trailing_double_nl", "block one\n\n", "block two"),
    ] {
        let raw_blocks = vec![
            PromptContentBlock {
                text: first.into(),
                stability: PromptStability::AgentScoped,
                cache_breakpoint: false,
            },
            PromptContentBlock {
                text: second.into(),
                stability: PromptStability::TurnScoped,
                cache_breakpoint: false,
            },
        ];
        let raw_messages =
            build_chat_completion_messages("sys", &[ConversationMessage::UserBlocks(raw_blocks)])
                .expect("raw user blocks should build");
        assert_eq!(
            raw_messages[1]["content"].as_str(),
            Some("block one\n\nblock two"),
            "case={case}"
        );
    }
}
