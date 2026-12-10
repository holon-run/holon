//! Tool schema contract tests.

use super::support::*;
use super::*;
use crate::provider::retry::{ProviderFailureKind, RetryDisposition};
use crate::provider::transports::OpenAiResponsesTransportContract;
use holon_domain::model_values::ModelVerbosity;
use serde_json::{json, Value};

#[test]
fn relaxed_emitted_schema_disables_additional_properties_recursively() {
    let schema = json!({
        "type": "object",
        "properties": {
            "payload": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" }
                }
            }
        }
    });
    let relaxed = emitted_tool_json_schema(&schema, ToolSchemaContract::Relaxed).unwrap();
    assert_eq!(relaxed["additionalProperties"], Value::Bool(false));
    assert_eq!(
        relaxed["properties"]["payload"]["additionalProperties"],
        Value::Bool(false)
    );
    validate_emitted_tool_schema(&relaxed, ToolSchemaContract::Relaxed).unwrap();
}

#[test]
fn openai_input_tool_result_cases() {
    for (case, tool_name, kind, input, expected_call_type) in [
        (
            "function_tool_round_trip",
            "ExecCommand",
            crate::provider::ModelToolCallKind::Function,
            json!({"cmd": "sed -n '1,40p' src/main.rs", "workdir": "."}),
            "function_call",
        ),
        (
            "apply_patch_function_tool",
            "ApplyPatch",
            crate::provider::ModelToolCallKind::Function,
            json!("--- /dev/null\n+++ b/note.txt\n@@ -0,0 +1,1 @@\n+hi\n"),
            "function_call",
        ),
        (
            "apply_patch_custom_tool",
            "ApplyPatch",
            crate::provider::ModelToolCallKind::Custom,
            json!("--- /dev/null\n+++ b/note.txt\n@@ -0,0 +1,1 @@\n+hi\n"),
            "custom_tool_call",
        ),
    ] {
        let input = build_openai_input(&[
            ConversationMessage::UserText("inspect".into()),
            ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
                id: "call_1".into(),
                name: tool_name.into(),
                input,
                kind,
                provider_data: None,
            }]),
            ConversationMessage::UserToolResults(vec![ToolResultBlock {
                tool_use_id: "call_1".into(),
                content: "file contents".into(),
                is_error: false,
                error: None,
            }]),
        ])
        .unwrap_or_else(|error| panic!("case={case}: input should build: {error}"));
        assert_eq!(input[1]["type"], json!(expected_call_type), "case={case}");
        assert_eq!(
            input[2]["type"],
            json!(format!("{expected_call_type}_output")),
            "case={case}"
        );
    }
}

#[test]
fn parse_openai_response_handles_text_and_function_calls() {
    let response = json!({
        "status": "completed",
        "usage": {
            "input_tokens": 11,
            "output_tokens": 7,
            "input_tokens_details": {
                "cached_tokens": 5
            }
        },
        "output": [
            {
                "type": "message",
                "content": [
                    { "type": "output_text", "text": "done" }
                ]
            },
            {
                "type": "function_call",
                "call_id": "call_1",
                "name": "ExecCommand",
                "arguments": "{\"cmd\":\"sed -n '1,40p' src/main.rs\",\"workdir\":\".\"}"
            }
        ]
    });
    let parsed = parse_openai_response(response).unwrap();
    assert_eq!(parsed.blocks.len(), 2);
    assert_eq!(parsed.input_tokens, 11);
    assert_eq!(parsed.output_tokens, 7);
    assert_eq!(
        parsed
            .cache_usage
            .as_ref()
            .map(|usage| usage.read_input_tokens),
        Some(5)
    );
    assert!(matches!(
        &parsed.blocks[1],
        ModelBlock::ToolUse {
            kind: crate::provider::ModelToolCallKind::Function,
            ..
        }
    ));
}

#[test]
fn model_tool_call_kind_serde_contract() {
    // Legacy tool_use blocks without a kind decode as function calls.
    let legacy: ModelBlock = serde_json::from_value(json!({
        "type": "tool_use",
        "id": "call_legacy",
        "name": "ApplyPatch",
        "input": {
            "patch": "legacy function probe"
        }
    }))
    .unwrap();
    assert!(matches!(
        legacy,
        ModelBlock::ToolUse {
            kind: crate::provider::ModelToolCallKind::Function,
            ..
        }
    ));

    // A custom kind round-trips through serde without being coerced.
    let block = ModelBlock::ToolUse {
        id: "call_custom".into(),
        name: "ApplyPatch".into(),
        input: json!("custom patch probe"),
        kind: crate::provider::ModelToolCallKind::Custom,
        provider_data: None,
    };
    let serialized = serde_json::to_value(&block).unwrap();
    assert_eq!(serialized["kind"], json!("custom"));
    let restored: ModelBlock = serde_json::from_value(serialized).unwrap();
    assert!(matches!(
        restored,
        ModelBlock::ToolUse {
            id: restored_id,
            name: restored_name,
            input: restored_input,
            kind: crate::provider::ModelToolCallKind::Custom,
            provider_data: None,
        } if restored_id == "call_custom"
            && restored_name == "ApplyPatch"
            && restored_input == json!("custom patch probe")
    ));
}

#[test]
fn parse_openai_response_handles_custom_tool_calls() {
    let response = json!({
        "status": "completed",
        "output": [
            {
                "type": "custom_tool_call",
                "call_id": "call_patch",
                "name": "ApplyPatch",
                "input": "--- /dev/null\n+++ b/note.txt\n@@ -0,0 +1,1 @@\n+hi\n"
            }
        ]
    });
    let parsed = parse_openai_response(response).unwrap();
    assert_eq!(parsed.blocks.len(), 1);
    match &parsed.blocks[0] {
        ModelBlock::ToolUse {
            id,
            name,
            input,
            kind,
            ..
        } => {
            assert_eq!(id, "call_patch");
            assert_eq!(name, "ApplyPatch");
            assert_eq!(*kind, crate::provider::ModelToolCallKind::Custom);
            assert_eq!(
                input.as_str(),
                Some("--- /dev/null\n+++ b/note.txt\n@@ -0,0 +1,1 @@\n+hi\n")
            );
        }
        _ => panic!("expected tool use block"),
    }
}

#[test]
fn parse_openai_response_falls_back_to_prompt_token_details_for_cached_tokens() {
    let response = json!({
        "status": "completed",
        "usage": {
            "input_tokens": 11,
            "output_tokens": 7,
            "prompt_tokens_details": {
                "cached_tokens": 3
            }
        },
        "output": [
            {
                "type": "message",
                "content": [
                    { "type": "output_text", "text": "done" }
                ]
            }
        ]
    });
    let parsed = parse_openai_response(response).unwrap();
    assert_eq!(
        parsed
            .cache_usage
            .as_ref()
            .map(|usage| usage.read_input_tokens),
        Some(3)
    );
}

#[test]
fn parse_openai_response_classifies_shape_errors_as_invalid_response() {
    let error = parse_openai_response(json!({
        "status": "completed",
        "output": [
            {
                "type": "function_call",
                "name": "ExecCommand",
                "arguments": "{}"
            }
        ]
    }))
    .err()
    .expect("missing call_id should fail");

    let classification = retry::classify_provider_error(&error);
    assert_eq!(classification.kind, ProviderFailureKind::InvalidResponse);
    assert_eq!(classification.disposition, RetryDisposition::FailFast);
}

#[test]
fn build_openai_responses_request_contract_cases() {
    for (case, contract, effort, verbosity) in [
        (
            "store_false_with_tools",
            OpenAiResponsesTransportContract::StandardJson,
            None,
            None,
        ),
        (
            "prompt_frame_cache_key",
            OpenAiResponsesTransportContract::StandardJson,
            None,
            None,
        ),
        (
            "standard_max_output_tokens",
            OpenAiResponsesTransportContract::StandardJson,
            None,
            None,
        ),
        (
            "codex_omits_max_output_tokens_and_reasoning",
            OpenAiResponsesTransportContract::CodexStreaming,
            None,
            None,
        ),
        (
            "codex_verbosity",
            OpenAiResponsesTransportContract::CodexStreaming,
            None,
            Some(ModelVerbosity::Low),
        ),
        (
            "codex_reasoning_effort",
            OpenAiResponsesTransportContract::CodexStreaming,
            Some("low"),
            None,
        ),
    ] {
        let request = match case {
            "prompt_frame_cache_key" => provider_turn_request_with_prompt_frame(),
            "store_false_with_tools" => ProviderTurnRequest::plain(
                "system",
                vec![ConversationMessage::UserText("hello".into())],
                vec![ToolSpec {
                    name: "ExecCommand".into(),
                    description: "Run a shell command".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "cmd": { "type": "string" }
                        },
                        "required": ["cmd"]
                    }),
                    freeform_grammar: None,
                }],
            ),
            _ => provider_turn_request(),
        };
        let body = build_openai_responses_request(
            "gpt-5.4",
            256,
            &request,
            contract,
            ToolSchemaContract::Relaxed,
            effort,
            verbosity,
        )
        .unwrap_or_else(|error| panic!("case={case}: request should build: {error}"));

        match case {
            "store_false_with_tools" => {
                assert_eq!(body["store"], Value::Bool(false), "case={case}");
            }
            "prompt_frame_cache_key" => {
                assert_eq!(
                    body["instructions"],
                    json!("rendered system"),
                    "case={case}"
                );
                assert_eq!(body["prompt_cache_key"], json!("cache-key"), "case={case}");
                assert_eq!(
                    body["input"][0]["content"][0]["text"],
                    json!("agent context"),
                    "case={case}"
                );
            }
            "standard_max_output_tokens" => {
                assert_eq!(body["max_output_tokens"], Value::from(256), "case={case}");
                assert!(body.get("stream").is_none(), "case={case}");
            }
            "codex_omits_max_output_tokens_and_reasoning" => {
                assert_eq!(body["stream"], Value::Bool(true), "case={case}");
                assert!(body.get("max_output_tokens").is_none(), "case={case}");
                assert!(body.get("reasoning").is_some(), "case={case}");
                assert_eq!(body["reasoning"], Value::Null, "case={case}");
                assert_eq!(body["include"], json!([]), "case={case}");
            }
            "codex_verbosity" => {
                assert_eq!(body["stream"], Value::Bool(true), "case={case}");
                assert_eq!(body["text"], json!({ "verbosity": "low" }), "case={case}");
            }
            _ => {
                assert_eq!(body["stream"], Value::Bool(true), "case={case}");
                assert!(body.get("max_output_tokens").is_none(), "case={case}");
                assert_eq!(body["reasoning"], json!({ "effort": "low" }), "case={case}");
                assert_eq!(
                    body["include"],
                    json!(["reasoning.encrypted_content"]),
                    "case={case}"
                );
            }
        }
    }
}
