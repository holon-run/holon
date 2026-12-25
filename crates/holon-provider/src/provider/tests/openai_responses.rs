//! OpenAI Responses API request/response lowering tests.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use super::support::*;
use super::*;
use crate::config::ProviderId;
use crate::provider::retry::{classify_provider_error, ProviderFailureKind, RetryDisposition};
use crate::provider::transports::{HttpTimeouts, HTTP_TIMEOUTS_OVERRIDE};
use crate::provider::{
    ContinuationScopeId, ProviderNativeWebSearchKind, ProviderNativeWebSearchRequest,
};
use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};

fn openai_tool_call_response(response_id: &str) -> Value {
    openai_tool_call_response_for(response_id, "exec-1")
}

fn openai_tool_call_response_for(response_id: &str, call_id: &str) -> Value {
    json!({
        "id": response_id,
        "status": "completed",
        "usage": { "input_tokens": 256, "output_tokens": 2 },
        "output": [{
            "type": "function_call",
            "id": "fc_non_persisted",
            "status": "completed",
            "call_id": call_id,
            "name": "ExecCommand",
            "arguments": "{\n  \"cmd\": \"printf ok\"\n}"
        }]
    })
}

fn openai_non_object_tool_call_response(response_id: &str) -> Value {
    json!({
        "id": response_id,
        "status": "completed",
        "usage": { "input_tokens": 256, "output_tokens": 2 },
        "output": [{
            "type": "function_call",
            "id": "fc_non_persisted",
            "status": "completed",
            "call_id": "invented-1",
            "name": "x_semantic_search",
            "arguments": "[\"holon\"]"
        }]
    })
}

fn xai_search_and_non_object_tool_call_response(response_id: &str) -> Value {
    json!({
        "id": response_id,
        "status": "completed",
        "usage": { "input_tokens": 256, "output_tokens": 2 },
        "output": [{
            "type": "x_search_call",
            "id": "search_1",
            "status": "completed"
        }, {
            "type": "function_call",
            "id": "fc_non_persisted",
            "status": "completed",
            "call_id": "invented-1",
            "name": "x_semantic_search",
            "arguments": "[\"holon\"]"
        }]
    })
}

fn openai_text_response(response_id: &str, text: &str) -> Value {
    openai_text_response_with_input_tokens(response_id, text, 2)
}

fn openai_text_response_with_input_tokens(
    response_id: &str,
    text: &str,
    input_tokens: u64,
) -> Value {
    json!({
        "id": response_id,
        "status": "completed",
        "usage": { "input_tokens": input_tokens, "output_tokens": 1 },
        "output": [{
            "type": "message",
            "id": "msg_non_persisted",
            "status": "completed",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": text }]
        }]
    })
}

fn openai_text_response_with_provider_metadata(response_id: &str, text: &str) -> Value {
    json!({
        "id": response_id,
        "status": "completed",
        "usage": { "input_tokens": 256, "output_tokens": 1 },
        "output": [{
            "type": "message",
            "id": "msg_non_persisted",
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": text,
                "annotations": [{ "type": "file_citation", "index": 0 }],
                "metadata": { "provider_only": true },
                "status": "completed"
            }]
        }]
    })
}

#[test]
fn openai_responses_preserves_url_citations_and_strips_sentinels() {
    let response = parse_openai_response(json!({
        "id": "resp_citations",
        "status": "completed",
        "usage": { "input_tokens": 10, "output_tokens": 5 },
        "output": [{
            "type": "message",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": "Current answer. \u{e200}cite\u{e202}turn0search0\u{e202}turn0search1\u{e201} After.",
                "annotations": [{
                    "type": "url_citation",
                    "url": "https://example.com/source",
                    "title": "Example Source",
                    "start_index": -1,
                    "end_index": 9999
                }, {
                    "type": "url_citation",
                    "url_citation": {
                        "url": "https://example.com/source",
                        "title": "Duplicate"
                    }
                }, {
                    "type": "url_citation",
                    "url": "javascript:alert(1)",
                    "title": "Unsafe"
                }, {
                    "type": "file_citation",
                    "file_id": "file_1"
                }]
            }]
        }]
    }))
    .unwrap();

    assert!(matches!(
        &response.blocks[0],
        ModelBlock::Text { text } if text == "Current answer.  After."
    ));
    assert!(matches!(
        &response.blocks[1],
        ModelBlock::Citations { citations }
            if citations == &vec![holon_domain::Citation {
                url: "https://example.com/source".to_string(),
                title: Some("Example Source".to_string()),
            }]
    ));
}

#[test]
fn openai_responses_strips_malformed_citation_without_consuming_following_text() {
    let response = parse_openai_response(openai_text_response(
        "resp_malformed_citation",
        "Before \u{e200}cite\u{e202}turn0search0\u{e202}turn0search1 normal answer",
    ))
    .unwrap();

    assert!(matches!(
        &response.blocks[0],
        ModelBlock::Text { text } if text == "Before  normal answer"
    ));
}

#[test]
fn openai_responses_parse_error_classification_cases() {
    for (case, response, expected_kind, expected_usage) in [
        (
            "empty_output_with_usage",
            json!({
                "id": "resp_empty",
                "status": "completed",
                "usage": { "input_tokens": 4, "output_tokens": 893 },
                "output": []
            }),
            ProviderFailureKind::EmptyResponse,
            Some((4, 893)),
        ),
        (
            "empty_message_content",
            json!({
                "id": "resp_empty_message",
                "status": "completed",
                "usage": { "input_tokens": 4, "output_tokens": 0 },
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": []
                }]
            }),
            ProviderFailureKind::EmptyResponse,
            None,
        ),
        (
            "empty_reasoning_text",
            json!({
                "id": "resp_empty_reasoning",
                "status": "completed",
                "usage": { "input_tokens": 4, "output_tokens": 12 },
                "output": [{
                    "type": "reasoning",
                    "content": [{ "type": "reasoning_text", "text": "" }]
                }]
            }),
            ProviderFailureKind::EmptyResponse,
            None,
        ),
        (
            "stripped_empty_text",
            json!({
                "id": "resp_stripped_empty",
                "status": "completed",
                "usage": { "input_tokens": 4, "output_tokens": 7 },
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "\u{e200}cite\u{e202}https://example.com/source\u{e201}"
                    }]
                }]
            }),
            ProviderFailureKind::EmptyResponse,
            None,
        ),
        (
            "citations_only_output",
            json!({
                "id": "resp_citations_only",
                "status": "completed",
                "usage": { "input_tokens": 4, "output_tokens": 7 },
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "",
                        "annotations": [{
                            "type": "url_citation",
                            "url_citation": { "url": "https://example.com/source", "title": "Example" }
                        }]
                    }]
                }]
            }),
            ProviderFailureKind::EmptyResponse,
            None,
        ),
        (
            "truncated_zero_countable_output",
            json!({
                "id": "resp_truncated_empty",
                "status": "incomplete",
                "incomplete_details": { "reason": "max_output_tokens" },
                "usage": { "input_tokens": 4, "output_tokens": 9 },
                "output": [{
                    "type": "reasoning",
                    "content": [{ "type": "reasoning_text", "text": "" }]
                }]
            }),
            ProviderFailureKind::EmptyResponse,
            None,
        ),
        (
            "nonempty_unsupported_items_fail_fast",
            json!({
                "id": "resp_unsupported",
                "status": "completed",
                "usage": { "input_tokens": 4, "output_tokens": 1 },
                "output": [{ "type": "unsupported_provider_item" }]
            }),
            ProviderFailureKind::InvalidResponse,
            None,
        ),
        (
            "malformed_message_content_fail_fast",
            json!({
                "id": "resp_malformed_message",
                "status": "completed",
                "usage": { "input_tokens": 4, "output_tokens": 0 },
                "output": [{
                    "type": "message",
                    "role": "assistant"
                }]
            }),
            ProviderFailureKind::InvalidResponse,
            None,
        ),
    ] {
        let error =
            parse_openai_response(response).expect_err(&format!("case={case}: should fail"));
        let classification = classify_provider_error(&error);
        assert_eq!(classification.kind, expected_kind, "case={case}");
        if expected_kind == ProviderFailureKind::EmptyResponse {
            assert_eq!(
                classification.disposition,
                RetryDisposition::Retryable,
                "case={case}"
            );
        } else {
            assert_eq!(
                classification.disposition,
                RetryDisposition::FailFast,
                "case={case}"
            );
        }
        if let Some((input_tokens, output_tokens)) = expected_usage {
            assert_eq!(
                crate::provider::provider_error_token_usage(&error)
                    .map(|usage| (usage.input_tokens, usage.output_tokens)),
                Some((input_tokens, output_tokens)),
                "case={case}"
            );
        }
    }
}

#[test]
fn openai_responses_keeps_truncated_partial_content_passthrough() {
    let response = parse_openai_response(json!({
        "id": "resp_truncated_partial",
        "status": "incomplete",
        "incomplete_details": { "reason": "max_output_tokens" },
        "usage": { "input_tokens": 4, "output_tokens": 9 },
        "output": [{
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": "partial answer" }]
        }]
    }))
    .expect("truncated response with partial content should parse");

    assert_eq!(response.stop_reason.as_deref(), Some("max_output_tokens"));
    assert!(matches!(
        response.blocks.as_slice(),
        [ModelBlock::Text { text }] if text == "partial answer"
    ));
}

fn openai_text_sse_response(response_id: &str, text: &str) -> String {
    openai_text_sse_response_with_input_tokens(response_id, text, 2)
}

fn openai_text_sse_response_with_input_tokens(
    response_id: &str,
    text: &str,
    input_tokens: u64,
) -> String {
    format!(
        concat!(
            "event: response.completed\n",
            "data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"{}\",\"status\":\"completed\",\"usage\":{{\"input_tokens\":{},\"output_tokens\":1}},\"output\":[{{\"type\":\"message\",\"id\":\"msg_non_persisted\",\"status\":\"completed\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"{}\"}}]}}]}}}}\n\n"
        ),
        response_id, input_tokens, text
    )
}

fn openai_reasoning_and_tool_call_sse_response(response_id: &str) -> String {
    format!(
        concat!(
            "event: response.completed\n",
            "data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"{}\",\"status\":\"completed\",\"usage\":{{\"input_tokens\":256,\"output_tokens\":4}},\"output\":[",
            "{{\"type\":\"reasoning\",\"id\":\"rs_non_persisted\",\"encrypted_content\":\"opaque-reasoning\"}},",
            "{{\"type\":\"function_call\",\"id\":\"fc_non_persisted\",\"call_id\":\"exec-1\",\"name\":\"ExecCommand\",\"arguments\":\"{{\\\"cmd\\\":\\\"printf ok\\\"}}\"}}",
            "]}}}}\n\n"
        ),
        response_id
    )
}

#[test]
fn reasoning_text_round_trips_without_becoming_assistant_text() {
    let encoded = serde_json::to_value(ModelBlock::ReasoningText {
        text: "durable provider reasoning".into(),
    })
    .unwrap();
    assert_eq!(
        encoded,
        json!({
            "type": "reasoning_text",
            "text": "durable provider reasoning",
        })
    );

    let decoded: ModelBlock = serde_json::from_value(encoded).unwrap();
    assert!(matches!(
        decoded,
        ModelBlock::ReasoningText { text } if text == "durable provider reasoning"
    ));

    let input = build_openai_input(&[ConversationMessage::AssistantBlocks(vec![
        ModelBlock::Text {
            text: "visible".into(),
        },
        ModelBlock::ReasoningText {
            text: "durable provider reasoning".into(),
        },
    ])])
    .unwrap();
    assert_eq!(input[0]["content"][0]["text"], json!("visible"));
    assert_eq!(input[1]["type"], json!("reasoning"));
    assert_eq!(
        input[1]["content"][0]["text"],
        json!("durable provider reasoning")
    );
}

fn openai_unicode_text_and_tool_call_sse_response(response_id: &str) -> String {
    let response = json!({
        "id": response_id,
        "status": "completed",
        "usage": { "input_tokens": 4, "output_tokens": 4 },
        "output": [{
            "type": "message",
            "id": "msg_unicode",
            "status": "completed",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": "中文😀" }]
        }, {
            "type": "function_call",
            "id": "fc_unicode",
            "call_id": "call_unicode",
            "name": "ApplyPatch",
            "arguments": "{\"path\":\"目录/文件😀.rs\"}"
        }]
    });
    format!(
        "event: response.completed\ndata: {}\n\n",
        json!({
            "type": "response.completed",
            "response": response,
        })
    )
}

fn provider_large_window_request_with_prompt_frame() -> ProviderTurnRequest {
    let mut request = provider_turn_request_with_prompt_frame();
    request.conversation = (0..8)
        .map(|index| ConversationMessage::UserText(format!("message {index}")))
        .collect();
    request
}

#[tokio::test]
async fn openai_responses_lowers_user_image_to_input_image() {
    let response_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let response_bodies_for_server = response_bodies.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = response_bodies_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                Json(openai_text_response("resp_1", "a red square"))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(ProviderTurnRequest::plain(
            "Describe the image.",
            vec![ConversationMessage::UserImage {
                prompt: "What is visible?".to_string(),
                media_type: "image/png".to_string(),
                data_base64: "iVBORw0KGgo=".to_string().into(),
                optional_history: false,
            }],
            Vec::new(),
        ))
        .await
        .unwrap();

    let response_bodies = response_bodies.lock().unwrap();
    let input = response_bodies[0]["input"].as_array().unwrap();
    assert_eq!(input.len(), 1);
    assert_eq!(input[0]["type"], json!("message"));
    assert_eq!(input[0]["role"], json!("user"));
    assert_eq!(
        input[0]["content"],
        json!([
            { "type": "input_text", "text": "What is visible?" },
            {
                "type": "input_image",
                "image_url": "data:image/png;base64,iVBORw0KGgo="
            }
        ])
    );
}

fn provider_nearly_large_window_request_with_prompt_frame() -> ProviderTurnRequest {
    let mut request = provider_turn_request_with_prompt_frame();
    request.conversation = (0..7)
        .map(|index| ConversationMessage::UserText(format!("message {index}")))
        .collect();
    request
}

fn provider_nearly_large_window_continuation_with_prompt_frame() -> ProviderTurnRequest {
    let mut request = provider_nearly_large_window_request_with_prompt_frame();
    request.conversation.extend([
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "exec-1".into(),
            name: "ExecCommand".into(),
            input: json!({ "cmd": "printf ok" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "exec-1".into(),
            content: "ok".into(),
            is_error: false,
            error: None,
        }]),
    ]);
    request
}

fn provider_large_window_continuation_with_prompt_frame() -> ProviderTurnRequest {
    let mut request = provider_large_window_request_with_prompt_frame();
    request.conversation.extend([
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "exec-1".into(),
            name: "ExecCommand".into(),
            input: json!({ "cmd": "printf ok" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "exec-1".into(),
            content: "ok".into(),
            is_error: false,
            error: None,
        }]),
    ]);
    request
}

fn provider_large_window_paired_request_with_prompt_frame() -> ProviderTurnRequest {
    provider_large_window_continuation_with_prompt_frame()
}

fn provider_large_window_paired_followup_with_prompt_frame() -> ProviderTurnRequest {
    let mut request = provider_large_window_paired_request_with_prompt_frame();
    request.conversation.extend([
        ConversationMessage::AssistantBlocks(vec![ModelBlock::Text {
            text: "ready".into(),
        }]),
        ConversationMessage::UserText("continue".into()),
    ]);
    request
}

fn provider_text_followup_with_prompt_frame(previous_text: &str) -> ProviderTurnRequest {
    let mut request = provider_turn_request_with_prompt_frame();
    request.conversation.extend([
        ConversationMessage::AssistantBlocks(vec![ModelBlock::Text {
            text: previous_text.into(),
        }]),
        ConversationMessage::UserText("continue".into()),
    ]);
    request
}

#[tokio::test]
async fn openai_responses_uses_incremental_continuation_for_strict_append() {
    incremental_continuation_after_local_rejection(false).await;
}

#[tokio::test]
async fn openai_responses_retains_native_continuation_after_unsent_dispatch_rejection() {
    incremental_continuation_after_local_rejection(true).await;
}

async fn incremental_continuation_after_local_rejection(reject_once: bool) {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let mut request = provider_continuation_request_with_prompt_frame();
    if reject_once {
        #[derive(Debug, Default)]
        struct RejectOnce(AtomicUsize);

        impl crate::provider::ProviderDispatchGuard for RejectOnce {
            fn before_dispatch(&self) -> anyhow::Result<()> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    anyhow::bail!("local cooldown before IO");
                }
                Ok(())
            }
        }
        request.dispatch_guard = Some(Arc::new(RejectOnce::default()));
        let error = provider.complete_turn(request.clone()).await.unwrap_err();
        assert!(crate::provider::is_dispatch_guard_rejected(&error));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }
    let response = provider.complete_turn(request).await.unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.request_lowering_mode.as_str()),
        Some("incremental_continuation")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
    assert_eq!(bodies[1]["instructions"], json!("rendered system"));
    assert_eq!(bodies[1]["input"].as_array().unwrap().len(), 1);
    assert_eq!(bodies[1]["input"][0]["type"], json!("function_call_output"));
}

#[tokio::test]
async fn openai_responses_normalizes_non_object_tool_arguments_before_continuation() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_non_object_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    let first = provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    assert_eq!(first.blocks.len(), 1);
    match &first.blocks[0] {
        ModelBlock::ToolUse {
            id, name, input, ..
        } => {
            assert_eq!(id, "invented-1");
            assert_eq!(name, "x_semantic_search");
            assert_eq!(input, &json!({ "_raw": ["holon"] }));
        }
        block => panic!("expected tool use, got {block:?}"),
    }

    let mut continuation = provider_turn_request_with_prompt_frame();
    continuation.conversation.extend([
        ConversationMessage::AssistantBlocks(first.blocks),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "invented-1".into(),
            content: "Failed: x_semantic_search not exposed for round".into(),
            is_error: true,
            error: None,
        }]),
    ]);
    let response = provider.complete_turn(continuation).await.unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.request_lowering_mode.as_str()),
        Some("incremental_continuation")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
    let incremental = bodies[1]["input"].as_array().unwrap();
    assert_eq!(incremental.len(), 1);
    assert_eq!(incremental[0]["type"], json!("function_call_output"));
}

#[tokio::test]
async fn openai_responses_replays_lossless_window_after_continuation_rejection() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                match attempts.fetch_add(1, Ordering::SeqCst) {
                    0 => Json(openai_tool_call_response("resp_1")).into_response(),
                    1 => (StatusCode::BAD_REQUEST, "continuation rejected").into_response(),
                    _ => Json(openai_text_response("resp_2", "done")).into_response(),
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let response = provider
        .complete_turn(provider_continuation_request_with_prompt_frame())
        .await
        .unwrap();

    let diagnostics = response.request_diagnostics.as_ref().unwrap();
    let timeline = diagnostics
        .transport_timeline
        .as_ref()
        .expect("OpenAI transport timeline");
    assert!(!timeline.streaming);
    assert!(timeline.request_started_at <= timeline.response_headers_at);
    let response_body_completed_at = timeline
        .response_body_completed_at
        .expect("OpenAI response body completion");
    assert!(timeline.response_headers_at <= response_body_completed_at);
    assert!(response_body_completed_at <= timeline.parse_completed_at);
    assert_eq!(diagnostics.request_lowering_mode, "provider_window_replay");
    let continuation = diagnostics.incremental_continuation.as_ref().unwrap();
    assert_eq!(continuation.status, "fallback_provider_window_replay");
    assert_eq!(
        continuation.fallback_reason.as_deref(),
        Some("previous_response_id_rejected")
    );
    assert_eq!(continuation.server_side_context_may_be_lost, None);
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
    assert!(bodies[2].get("previous_response_id").is_none());
    assert_eq!(bodies[2]["input"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn xai_native_search_preserves_continuation_after_rejected_internal_tool_call() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    Json(xai_search_and_non_object_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let fixture = ProviderFixture::openai("xai-key");
    let mut provider_config = fixture.config.clone();
    provider_config.id = ProviderId::parse("xai").unwrap();
    provider_config.route_provider = ProviderId::parse("xai").unwrap();
    provider_config.base_url = base_url;
    let provider = OpenAiProvider::from_runtime_config(
        &provider_config,
        "grok-4.5",
        TEST_OUTPUT_TOKENS,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let mut first_request = provider_turn_request_with_prompt_frame();
    first_request.native_web_search = Some(ProviderNativeWebSearchRequest {
        kind: ProviderNativeWebSearchKind::Xai,
        provider_id: "xai".into(),
        provider_model_ref: "xai/grok-4.5".into(),
        advertised_tool_type: "web_search".into(),
        backend_kind: "xai_web_search_x_search".into(),
        max_results: Some(5),
    });
    let first = provider.complete_turn(first_request.clone()).await.unwrap();
    assert_eq!(first.blocks.len(), 1);

    let mut continuation = first_request;
    continuation.conversation.extend([
        ConversationMessage::AssistantBlocks(first.blocks),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "invented-1".into(),
            content: "Failed: x_semantic_search not exposed for round".into(),
            is_error: true,
            error: None,
        }]),
    ]);
    let response = provider.complete_turn(continuation).await.unwrap();

    let diagnostics = response
        .request_diagnostics
        .as_ref()
        .expect("request diagnostics");
    assert_eq!(
        diagnostics.request_lowering_mode,
        "incremental_continuation_omit_instructions"
    );
    assert_eq!(
        diagnostics
            .incremental_continuation
            .as_ref()
            .and_then(|continuation| continuation.server_side_context_may_be_lost),
        None
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
    let incremental = bodies[1]["input"].as_array().unwrap();
    assert_eq!(incremental.len(), 1);
    assert_eq!(incremental[0]["type"], json!("function_call_output"));
}

#[tokio::test]
async fn xai_native_search_refuses_lossy_replay_after_continuation_rejection() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    Json(xai_search_and_non_object_tool_call_response("resp_1")).into_response()
                } else {
                    (StatusCode::BAD_REQUEST, "continuation rejected").into_response()
                }
            }
        }),
    ))
    .await;
    let fixture = ProviderFixture::openai("xai-key");
    let mut provider_config = fixture.config.clone();
    provider_config.id = ProviderId::parse("xai").unwrap();
    provider_config.route_provider = ProviderId::parse("xai").unwrap();
    provider_config.base_url = base_url;
    let provider = OpenAiProvider::from_runtime_config(
        &provider_config,
        "grok-4.5",
        TEST_OUTPUT_TOKENS,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let mut first_request = provider_turn_request_with_prompt_frame();
    first_request.native_web_search = Some(ProviderNativeWebSearchRequest {
        kind: ProviderNativeWebSearchKind::Xai,
        provider_id: "xai".into(),
        provider_model_ref: "xai/grok-4.5".into(),
        advertised_tool_type: "web_search".into(),
        backend_kind: "xai_web_search_x_search".into(),
        max_results: Some(5),
    });
    let first = provider.complete_turn(first_request.clone()).await.unwrap();
    let mut continuation = first_request;
    continuation.conversation.extend([
        ConversationMessage::AssistantBlocks(first.blocks),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "invented-1".into(),
            content: "Failed: x_semantic_search not exposed for round".into(),
            is_error: true,
            error: None,
        }]),
    ]);

    let error = provider.complete_turn(continuation).await.unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("refused provider-window replay"));
    assert!(message.contains("server_side_search_context"));
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
}

#[tokio::test]
async fn xai_native_search_fallback_warns_when_server_context_may_be_lost() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    Json(xai_search_and_non_object_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let fixture = ProviderFixture::openai("xai-key");
    let mut provider_config = fixture.config.clone();
    provider_config.id = ProviderId::parse("xai").unwrap();
    provider_config.route_provider = ProviderId::parse("xai").unwrap();
    provider_config.base_url = base_url;
    let provider = OpenAiProvider::from_runtime_config(
        &provider_config,
        "grok-4.5",
        TEST_OUTPUT_TOKENS,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let mut request = provider_turn_request_with_prompt_frame();
    request.prompt_frame.cache.as_mut().unwrap().agent_id =
        "xai-native-search-fallback-warning".into();
    request.native_web_search = Some(ProviderNativeWebSearchRequest {
        kind: ProviderNativeWebSearchKind::Xai,
        provider_id: "xai".into(),
        provider_model_ref: "xai/grok-4.5".into(),
        advertised_tool_type: "web_search".into(),
        backend_kind: "xai_web_search_x_search".into(),
        max_results: Some(5),
    });
    let first = provider.complete_turn(request.clone()).await.unwrap();
    request.conversation.extend([
        ConversationMessage::AssistantBlocks(first.blocks),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "invented-1".into(),
            content: "Failed: x_semantic_search not exposed for round".into(),
            is_error: true,
            error: None,
        }]),
    ]);
    request
        .native_web_search
        .as_mut()
        .unwrap()
        .advertised_tool_type = "web_search_preview".into();
    let response = provider.complete_turn(request).await.unwrap();

    let continuation = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
        .expect("incremental continuation diagnostics");
    assert_eq!(
        continuation.fallback_reason.as_deref(),
        Some("request_shape_changed")
    );
    assert_eq!(continuation.server_side_context_may_be_lost, Some(true));
    let bodies = captured_bodies.lock().unwrap();
    assert!(bodies[1].get("previous_response_id").is_none());
}

#[tokio::test]
async fn xai_responses_omits_instructions_only_for_incremental_continuation() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let fixture = ProviderFixture::openai("xai-key");
    let mut provider_config = fixture.config.clone();
    provider_config.id = ProviderId::parse("xai").unwrap();
    provider_config.route_provider = ProviderId::parse("xai").unwrap();
    provider_config.base_url = base_url;
    let provider = OpenAiProvider::from_runtime_config(
        &provider_config,
        "grok-4.5",
        TEST_OUTPUT_TOKENS,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let response = provider
        .complete_turn(provider_continuation_request_with_prompt_frame())
        .await
        .unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.request_lowering_mode.as_str()),
        Some("incremental_continuation_omit_instructions")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["instructions"], json!("rendered system"));
    assert_eq!(bodies[0]["store"], json!(true));
    assert!(bodies[0].get("tools").is_none());
    assert!(bodies[0].get("tool_choice").is_none());
    assert!(bodies[0].get("parallel_tool_calls").is_none());
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
    assert_eq!(bodies[1]["store"], json!(true));
    assert!(bodies[1].get("instructions").is_none());
    assert_eq!(bodies[1]["input"].as_array().unwrap().len(), 1);
    assert_eq!(bodies[1]["input"][0]["type"], json!("function_call_output"));
}

#[tokio::test]
async fn xai_responses_prompt_change_keeps_instructions_and_uses_full_request() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let fixture = ProviderFixture::openai("xai-key");
    let mut provider_config = fixture.config.clone();
    provider_config.id = ProviderId::parse("xai").unwrap();
    provider_config.route_provider = ProviderId::parse("xai").unwrap();
    provider_config.base_url = base_url;
    let provider = OpenAiProvider::from_runtime_config(
        &provider_config,
        "grok-4.5",
        TEST_OUTPUT_TOKENS,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let mut changed = provider_continuation_request_with_prompt_frame();
    changed.prompt_frame.system_prompt = "changed rendered system".into();
    let response = provider.complete_turn(changed).await.unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("request_shape_changed")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].get("previous_response_id").is_none());
    assert_eq!(bodies[1]["instructions"], json!("changed rendered system"));
    assert_eq!(bodies[1]["store"], json!(true));
    assert!(bodies[1]["input"].as_array().unwrap().len() > 1);
}

#[tokio::test]
async fn openai_responses_uses_incremental_continuation_when_text_output_has_provider_metadata() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_text_response_with_provider_metadata(
                        "resp_1", "ready",
                    ))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let response = provider
        .complete_turn(provider_text_followup_with_prompt_frame("ready"))
        .await
        .unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.request_lowering_mode.as_str()),
        Some("incremental_continuation")
    );
    let diagnostics = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
        .expect("incremental diagnostics");
    assert_eq!(diagnostics.status, "hit");
    assert_eq!(diagnostics.fallback_reason, None);
    assert_eq!(diagnostics.incremental_input_items, Some(1));
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
    assert_eq!(bodies[1]["input"].as_array().unwrap().len(), 1);
    assert_eq!(bodies[1]["input"][0]["role"], json!("user"));
}

#[tokio::test]
async fn openai_codex_append_match_replays_provider_window_without_previous_response_id() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/codex/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                let response = if attempt == 0 {
                    openai_text_sse_response("resp_1", "ready")
                } else {
                    openai_text_sse_response("resp_2", "done")
                };
                ([("content-type", "text/event-stream")], response)
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = base_url;
    let provider = codex_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let response = provider
        .complete_turn(provider_text_followup_with_prompt_frame("ready"))
        .await
        .unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.request_lowering_mode.as_str()),
        Some("provider_window_replay")
    );
    let diagnostics = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
        .expect("incremental diagnostics");
    assert_eq!(diagnostics.status, "hit");
    assert_eq!(diagnostics.fallback_reason, None);
    assert_eq!(diagnostics.incremental_input_items, Some(1));
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].get("previous_response_id").is_none());
    let input = bodies[1]["input"].as_array().unwrap();
    assert_eq!(input.len(), 3);
    assert_eq!(input[1]["role"], json!("assistant"));
    assert_eq!(input[2]["role"], json!("user"));
}

#[tokio::test]
async fn openai_codex_remote_compact_route_cases() {
    for (case, base_url) in [
        ("legacy_base_url", None),
        ("new_base_url_with_codex_path", Some("/codex")),
    ] {
        openai_codex_remote_compact_route_case(case, base_url).await;
    }
}

async fn openai_codex_remote_compact_route_case(case: &str, base_url_suffix: Option<&str>) {
    let response_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let response_bodies_for_server = response_bodies.clone();
    let compact_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let compact_bodies_for_server = compact_bodies.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/codex/responses",
                post(move |Json(body): Json<Value>| {
                    let captured = response_bodies_for_server.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        (
                            [("content-type", "text/event-stream")],
                            openai_text_sse_response_with_input_tokens("resp_1", "ready", 256),
                        )
                    }
                }),
            )
            .route(
                "/codex/responses/compact",
                post(move |Json(body): Json<Value>| {
                    let captured = compact_bodies_for_server.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        Json(json!({
                            "output": [
                                { "type": "compaction", "encrypted_content": "opaque" }
                            ]
                        }))
                    }
                }),
            ),
    )
    .await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = match base_url_suffix {
        Some(suffix) => format!("{base_url}{suffix}"),
        None => base_url,
    };
    let provider = codex_provider(&fixture, 128);

    let response = provider
        .complete_turn(provider_large_window_paired_request_with_prompt_frame())
        .await
        .unwrap_or_else(|error| panic!("case={case}: turn should complete: {error}"));

    assert_eq!(response_bodies.lock().unwrap().len(), 1, "case={case}");
    assert_eq!(compact_bodies.lock().unwrap().len(), 1, "case={case}");
    let remote_compaction = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
        .unwrap_or_else(|| panic!("case={case}: remote compaction diagnostics"));
    assert_eq!(remote_compaction.status, "compacted", "case={case}");
    assert_eq!(
        remote_compaction.endpoint_kind.as_deref(),
        Some("responses_compact"),
        "case={case}"
    );
}

#[tokio::test]
async fn openai_codex_remote_compact_sanitizes_ids_and_retains_unpaired_tail() {
    let response_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let response_bodies_for_server = response_bodies.clone();
    let compact_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let compact_bodies_for_server = compact_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/codex/responses",
                post(move |Json(body): Json<Value>| {
                    let captured = response_bodies_for_server.clone();
                    let attempts = attempts_for_server.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                        let response = if attempt == 0 {
                            openai_reasoning_and_tool_call_sse_response("resp_1")
                        } else {
                            openai_text_sse_response("resp_2", "done")
                        };
                        ([("content-type", "text/event-stream")], response)
                    }
                }),
            )
            .route(
                "/codex/responses/compact",
                post(move |Json(body): Json<Value>| {
                    let captured = compact_bodies_for_server.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        Json(json!({
                            "output": [
                                { "type": "compaction", "encrypted_content": "opaque-compact" }
                            ]
                        }))
                    }
                }),
            ),
    )
    .await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = base_url;
    let provider = codex_provider(&fixture, 128);

    let first = provider
        .complete_turn(provider_large_window_request_with_prompt_frame())
        .await
        .unwrap();
    provider
        .complete_turn(provider_large_window_continuation_with_prompt_frame())
        .await
        .unwrap();

    let remote_compaction = first
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
        .expect("remote compaction diagnostics");
    assert_eq!(remote_compaction.status, "compacted");
    assert_eq!(remote_compaction.input_items, Some(9));

    let compact_bodies = compact_bodies.lock().unwrap();
    assert_eq!(compact_bodies.len(), 1);
    let compact_input = compact_bodies[0]["input"].as_array().unwrap();
    assert_eq!(compact_input.len(), 9);
    assert!(compact_bodies[0].to_string().contains("opaque-reasoning"));
    assert!(!compact_bodies[0].to_string().contains("rs_non_persisted"));
    assert!(!compact_bodies[0].to_string().contains("fc_non_persisted"));
    assert!(!compact_bodies[0].to_string().contains("exec-1"));

    let response_bodies = response_bodies.lock().unwrap();
    assert_eq!(response_bodies.len(), 2);
    let second_input = response_bodies[1]["input"].as_array().unwrap();
    assert_eq!(second_input[0]["type"], json!("compaction"));
    assert_eq!(second_input[1]["type"], json!("function_call"));
    assert_eq!(second_input[2]["type"], json!("function_call_output"));
    assert_eq!(second_input[1]["call_id"], json!("exec-1"));
    assert_eq!(second_input[2]["call_id"], json!("exec-1"));
}

#[tokio::test]
async fn openai_responses_caches_unsupported_remote_compact_endpoint() {
    let compact_attempts = Arc::new(AtomicUsize::new(0));
    let compact_attempts_for_server = compact_attempts.clone();
    let response_attempts = Arc::new(AtomicUsize::new(0));
    let response_attempts_for_server = response_attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(move |Json(_body): Json<Value>| {
                    let attempts = response_attempts_for_server.clone();
                    async move {
                        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                        if attempt == 0 {
                            Json(openai_text_response_with_input_tokens(
                                "resp_1", "ready", 256,
                            ))
                        } else {
                            Json(openai_text_response("resp_2", "done"))
                        }
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(move |Json(_body): Json<Value>| {
                    let attempts = compact_attempts_for_server.clone();
                    async move {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::NOT_FOUND,
                            Json(json!({ "detail": "Not Found" })),
                        )
                    }
                }),
            ),
    )
    .await;
    let mut fixture = ProviderFixture::openai(&unique_test_credential("openai-key"));
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 128);

    let first = provider
        .complete_turn(provider_large_window_paired_request_with_prompt_frame())
        .await
        .unwrap();
    let second = provider
        .complete_turn(provider_large_window_paired_followup_with_prompt_frame())
        .await
        .unwrap();

    let first_compaction = first
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
        .expect("first remote compaction diagnostics");
    assert_eq!(first_compaction.status, "unsupported_endpoint");
    assert_eq!(first_compaction.http_status, Some(404));

    let second_compaction = second
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
        .expect("second remote compaction diagnostics");
    assert_eq!(second_compaction.status, "skipped_unsupported_endpoint");
    assert_eq!(second_compaction.http_status, Some(404));
    assert_eq!(compact_attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn openai_responses_reports_non_persisted_compact_item_ids_without_endpoint_cache() {
    let compact_attempts = Arc::new(AtomicUsize::new(0));
    let compact_attempts_for_server = compact_attempts.clone();
    let response_attempts = Arc::new(AtomicUsize::new(0));
    let response_attempts_for_server = response_attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(move |Json(_body): Json<Value>| {
                    let attempts = response_attempts_for_server.clone();
                    async move {
                        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                        if attempt == 0 {
                            Json(openai_text_response_with_input_tokens(
                                "resp_1", "ready", 256,
                            ))
                        } else {
                            Json(openai_text_response("resp_2", "done"))
                        }
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(move |Json(_body): Json<Value>| {
                    let attempts = compact_attempts_for_server.clone();
                    async move {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::NOT_FOUND,
                            Json(json!({
                                "error": {
                                    "message": "Item with id 'rs_missing' not found. Items are not persisted when `store` is set to false. Try again with `store` set to true, or remove this item from your input.",
                                    "type": "invalid_request_error",
                                    "param": "input",
                                    "code": null
                                }
                            })),
                        )
                    }
                }),
            ),
    )
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 128);

    let first = provider
        .complete_turn(provider_large_window_paired_request_with_prompt_frame())
        .await
        .unwrap();
    let second = provider
        .complete_turn(provider_large_window_paired_followup_with_prompt_frame())
        .await
        .unwrap();

    for response in [first, second] {
        let compaction = response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
            .expect("remote compaction diagnostics");
        assert_eq!(compaction.status, "invalid_non_persisted_item_id");
        assert_eq!(compaction.http_status, Some(404));
    }
    assert_eq!(compact_attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn openai_codex_streaming_incomplete_max_output_tokens_returns_recoverable_response() {
    let base_url = spawn_test_server(Router::new().route(
        "/codex/responses",
        post(|Json(_body): Json<Value>| async {
            (
                [("content-type", "text/event-stream")],
                concat!(
                    "event: response.output_item.done\n",
                    "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"partial report\"}]}}\n\n",
                    "event: response.incomplete\n",
                    "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_1\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\n"
                ),
            )
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = base_url;
    let provider = codex_provider(&fixture, 2048);

    let response = provider
        .complete_turn(provider_turn_request())
        .await
        .unwrap();

    assert_eq!(response.stop_reason.as_deref(), Some("max_output_tokens"));
    assert_eq!(response.input_tokens, 5);
    assert_eq!(response.output_tokens, 3);
    assert!(matches!(
        &response.blocks[0],
        ModelBlock::Text { text } if text == "partial report"
    ));
}

#[tokio::test]
async fn openai_codex_streaming_preserves_utf8_across_every_http_chunk_boundary() {
    let body = openai_unicode_text_and_tool_call_sse_response("resp_unicode");
    let chunks = body.as_bytes().chunks(1).collect::<Vec<_>>();
    let raw_response = chunked_http_response(&chunks);
    let base_url = spawn_raw_http_server_bytes_sequence(vec![raw_response]).await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = base_url;
    let provider = single_route(
        "openai-codex",
        "gpt-5.4",
        Arc::new(codex_provider(&fixture, 2048)),
    );

    let response = provider
        .complete_turn(provider_turn_request())
        .await
        .unwrap();

    assert!(matches!(
        &response.blocks[0],
        ModelBlock::Text { text } if text == "中文😀"
    ));
    assert!(matches!(
        &response.blocks[1],
        ModelBlock::ToolUse { name, input, .. }
            if name == "ApplyPatch" && *input == json!({"path": "目录/文件😀.rs"})
    ));
}

#[tokio::test]
async fn openai_codex_retries_streaming_body_read_interruptions() {
    let interrupted = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n20\r\nevent: response.created\n".to_vec();
    let body = openai_text_sse_response("resp_ok", "retry ok");
    let complete = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes();
    let base_url = spawn_raw_http_server_bytes_sequence(vec![interrupted, complete]).await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = base_url;
    let provider = single_route(
        "openai-codex",
        "gpt-5.4",
        Arc::new(codex_provider(&fixture, 2048)),
    );

    let (response, diagnostics) = provider
        .complete_turn_with_diagnostics(provider_turn_request())
        .await
        .expect("stream body interruption should retry and recover");

    assert!(matches!(
        &response.blocks[0],
        ModelBlock::Text { text } if text == "retry ok"
    ));
    let timeline = diagnostics.expect("missing attempt timeline");
    assert_eq!(timeline.attempts.len(), 2);
    assert_eq!(
        timeline.attempts[0].failure_kind.as_deref(),
        Some("connection")
    );
    assert_eq!(
        timeline.attempts[0].disposition.as_deref(),
        Some("retryable")
    );
    assert_eq!(
        timeline.attempts[0]
            .transport_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.stage.as_str()),
        Some("streaming_response_body")
    );
    let diag = timeline.attempts[0]
        .transport_diagnostics
        .as_ref()
        .expect("attempt 0 must carry streaming diagnostics");
    assert_eq!(diag.streaming, Some(true));
    assert_eq!(diag.response_stream_started, Some(true));
    assert_eq!(diag.status, Some(200));
    assert_eq!(
        diag.stream_read_error,
        Some(crate::provider::ProviderStreamReadError::ChunkRead)
    );
    assert_eq!(diag.stream_body_bytes_received, Some(24));
    assert_eq!(diag.stream_chunk_count, Some(1));
    assert_eq!(diag.sse_event_count, Some(0));
    assert!(diag
        .reqwest
        .as_ref()
        .is_some_and(|req| req.is_body || req.is_decode));
    assert!(!diag.source_chain.is_empty());
    assert!(diag.source_chain.len() <= crate::provider::retry::TRANSPORT_SOURCE_CHAIN_MAX_ENTRIES);
    assert_eq!(
        timeline.attempts[1].outcome,
        ProviderAttemptOutcome::Succeeded
    );
}

#[tokio::test]
async fn openai_codex_retries_streaming_idle_timeout_interruptions() {
    // First response sends headers immediately, then stalls before the first SSE chunk.
    let delayed_headers =
        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n".to_vec();
    let delayed_chunk = b"20\r\nevent: response.created\n".to_vec();
    let body = openai_text_sse_response("resp_ok", "retry ok");
    let complete = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes();
    let base_url = spawn_raw_http_server_scripted(vec![
        vec![(0, delayed_headers), (400, delayed_chunk)],
        vec![(0, complete)],
    ])
    .await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = base_url;
    let provider = single_route(
        "openai-codex",
        "gpt-5.4",
        Arc::new(codex_provider(&fixture, 2048)),
    );

    let timeouts = HttpTimeouts {
        idle: std::time::Duration::from_millis(100),
        ..crate::provider::transports::test_http_timeouts()
    };
    let (response, diagnostics) = HTTP_TIMEOUTS_OVERRIDE
        .scope(
            timeouts,
            provider.complete_turn_with_diagnostics(provider_turn_request()),
        )
        .await
        .expect("idle timeout interruption should retry and recover");

    assert!(matches!(
        &response.blocks[0],
        ModelBlock::Text { text } if text == "retry ok"
    ));
    let timeline = diagnostics.expect("missing attempt timeline");
    assert_eq!(timeline.attempts.len(), 2);
    assert_eq!(
        timeline.attempts[0].failure_kind.as_deref(),
        Some("timeout")
    );
    assert_eq!(
        timeline.attempts[0].disposition.as_deref(),
        Some("retryable")
    );
    let diag = timeline.attempts[0]
        .transport_diagnostics
        .as_ref()
        .expect("idle timeout attempt must carry streaming diagnostics");
    assert_eq!(diag.stage, "streaming_response_body");
    assert_eq!(diag.streaming, Some(true));
    assert_eq!(diag.response_stream_started, Some(true));
    assert_eq!(diag.status, Some(200));
    assert_eq!(
        diag.stream_read_error,
        Some(crate::provider::ProviderStreamReadError::IdleTimeout)
    );
    assert_eq!(diag.stream_body_bytes_received, Some(0));
    assert_eq!(diag.stream_chunk_count, Some(0));
    assert_eq!(diag.sse_event_count, Some(0));
    assert!(diag.reqwest.is_none());
    assert!(diag
        .source_chain
        .iter()
        .any(|line| line.contains("timed out waiting for SSE chunk")));
    assert_eq!(
        timeline.attempts[1].outcome,
        ProviderAttemptOutcome::Succeeded
    );
}

#[tokio::test]
async fn openai_codex_streaming_body_read_failure_counts_sse_events_and_writes_failure_trace() {
    let headers = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n".to_vec();
    let chunk1_body = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n",
        ": keepalive\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hel\"}\n\n",
    );
    let chunk2_body = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"lo\"}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial",
    );
    let frame_chunk = |payload: &str| -> Vec<u8> {
        format!("{:x}\r\n{}\r\n", payload.len(), payload).into_bytes()
    };
    // Declare a 0x40-byte chunk then close the TCP stream before any payload bytes arrive
    // so response.chunk() fails directly without adding chunk count or received bytes.
    let truncated_chunk3 = b"40\r\n".to_vec();

    let base_url = spawn_raw_http_server_scripted(vec![vec![
        (0, headers),
        (20, frame_chunk(chunk1_body)),
        (20, frame_chunk(chunk2_body)),
        (20, truncated_chunk3),
    ]])
    .await;

    let home = tempfile::tempdir().unwrap();
    let trace = crate::provider::http_trace::ProviderHttpTrace::failure_only_for_tests(home.path());
    let client = reqwest::Client::new();
    let url = format!("{base_url}/responses?api_key=must-not-leak");
    let error =
        crate::provider::transports::openai::responses::send::send_openai_responses_streaming_request_ref(
        &client,
        url,
        &json!({ "model": "gpt-5.4", "stream": true }),
        vec![("authorization", "Bearer must-not-leak".into())],
        crate::provider::transports::test_http_timeouts(),
        Some(&trace),
        Some("agent-stream-diag"),
        "openai-codex",
        "openai-codex/gpt-5.4",
        None,
    )
    .await
    .expect_err("truncated chunked response must fail body read");

    let classification = classify_provider_error(&error);
    assert_eq!(classification.kind, ProviderFailureKind::Connection);
    assert_eq!(classification.disposition, RetryDisposition::Retryable);

    let diag = crate::provider::provider_transport_diagnostics(&error)
        .expect("body read failure must carry transport diagnostics");
    let expected_bytes = (chunk1_body.len() + chunk2_body.len()) as u64;
    assert_eq!(diag.stage, "streaming_response_body");
    assert_eq!(diag.streaming, Some(true));
    assert_eq!(diag.response_stream_started, Some(true));
    assert_eq!(diag.provider.as_deref(), Some("openai-codex"));
    assert_eq!(diag.model_ref.as_deref(), Some("openai-codex/gpt-5.4"));
    assert_eq!(diag.status, Some(200));
    assert!(diag
        .url
        .as_deref()
        .is_some_and(|url| !url.contains("must-not-leak")));
    assert_eq!(
        diag.stream_read_error,
        Some(crate::provider::ProviderStreamReadError::ChunkRead)
    );
    assert_eq!(diag.stream_body_bytes_received, Some(expected_bytes));
    assert_eq!(diag.stream_chunk_count, Some(2));
    assert_eq!(diag.sse_event_count, Some(3));
    assert!(diag
        .reqwest
        .as_ref()
        .is_some_and(|req| req.is_body || req.is_decode));
    assert!(!diag.source_chain.is_empty());

    let trace_diag = diag
        .http_trace
        .as_ref()
        .expect("failure-only trace must be flushed on stream read failure");
    assert_eq!(trace_diag.mode, "failure_only");
    assert_eq!(trace_diag.status, Some(200));
    let raw_trace = std::fs::read_to_string(&trace_diag.path).unwrap();
    assert!(!raw_trace.contains("must-not-leak"));
    let events: Vec<Value> = raw_trace
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events[0]["type"], "request");
    assert!(events.iter().any(|event| event["type"] == "timeout_policy"));
    assert!(events
        .iter()
        .any(|event| event["type"] == "response_headers" && event["status"] == 200));
    let failure_marker = events
        .iter()
        .find(|event| event["type"] == "stream_failure")
        .expect("trace must record stream_failure marker");
    assert_eq!(failure_marker["stream_read_error"], "chunk_read");
    assert_eq!(
        failure_marker["stream_body_bytes_received"],
        json!(expected_bytes)
    );
    assert_eq!(failure_marker["stream_chunk_count"], 2);
    assert_eq!(failure_marker["sse_event_count"], 3);
    assert!(failure_marker["source_chain"]
        .as_array()
        .is_some_and(|chain| !chain.is_empty()));
    let summary = events
        .iter()
        .find(|event| event["type"] == "response_phase_summary")
        .expect("trace must record response_phase_summary");
    assert_eq!(summary["stream_body_bytes_received"], json!(expected_bytes));
    assert_eq!(summary["stream_chunk_count"], 2);
    assert_eq!(summary["sse_event_count"], 3);
}

#[tokio::test]
async fn openai_codex_streaming_sse_json_parse_failure_omits_stream_read_error() {
    let sse_body = "event: response.output_text.delta\ndata: {not-valid-json\n\n";
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        sse_body.len(),
        sse_body
    )
    .into_bytes();
    let base_url = spawn_raw_http_server_bytes_sequence(vec![response]).await;
    let mut fixture = ProviderFixture::codex();
    fixture.config.base_url = base_url;
    let provider = single_route(
        "openai-codex",
        "gpt-5.4",
        Arc::new(codex_provider(&fixture, 2048)),
    );

    let error = provider
        .complete_turn_with_diagnostics(provider_turn_request())
        .await
        .expect_err("malformed SSE JSON must fail fast");

    let timeline = crate::provider::provider_attempt_timeline(&error).expect("missing timeline");
    assert_eq!(timeline.attempts.len(), 1);
    assert_eq!(
        timeline.attempts[0].failure_kind.as_deref(),
        Some("invalid_response")
    );
    let diag = timeline.attempts[0]
        .transport_diagnostics
        .as_ref()
        .expect("streaming parse failure carries diagnostics");
    assert_eq!(diag.streaming, Some(true));
    assert_eq!(diag.stage, "streaming_response_body");
    assert_eq!(diag.stream_read_error, None);
}

#[tokio::test]
async fn openai_responses_compacts_safe_prefix_without_item_count_gate() {
    let response_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let response_bodies_for_server = response_bodies.clone();
    let compact_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let compact_bodies_for_server = compact_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(
                    move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                        let captured = response_bodies_for_server.clone();
                        let attempts = attempts_for_server.clone();
                        async move {
                            assert_eq!(headers["x-compaction-route"], "same-route-value");
                            captured.lock().unwrap().push(body);
                            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                            let response = match attempt {
                                0 => openai_tool_call_response("resp_1"),
                                _ => openai_text_response("resp_2", "done"),
                            };
                            Json(response)
                        }
                    },
                ),
            )
            .route(
                "/responses/compact",
                post(
                    move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                        let captured = compact_bodies_for_server.clone();
                        async move {
                            assert_eq!(headers["x-compaction-route"], "same-route-value");
                            captured.lock().unwrap().push(body);
                            Json(json!({
                                "output": [
                                    { "type": "compaction", "encrypted_content": "opaque" }
                                ]
                            }))
                        }
                    },
                ),
            ),
    )
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    fixture.config.headers =
        serde_json::from_value(json!({"x-compaction-route":"same-route-value"})).unwrap();
    let provider = responses_provider(&fixture, 128);

    let response = provider
        .complete_turn(provider_nearly_large_window_request_with_prompt_frame())
        .await
        .unwrap();
    let second = provider
        .complete_turn(provider_nearly_large_window_continuation_with_prompt_frame())
        .await
        .unwrap();

    let remote_compaction = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
        .expect("remote compaction diagnostics");
    assert_eq!(remote_compaction.status, "compacted");
    assert_eq!(remote_compaction.input_items, Some(7));

    assert!(
        second
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
            .is_none(),
        "the second request should replay the compacted prefix and retained tool tail without another compact pass"
    );
    assert_eq!(
        remote_compaction.trigger_reason.as_deref(),
        Some("token_budget_pressure")
    );
    assert_eq!(remote_compaction.trigger_input_tokens, Some(128));

    let response_bodies = response_bodies.lock().unwrap();
    assert_eq!(response_bodies.len(), 2);
    assert!(response_bodies[1].get("previous_response_id").is_none());
    let second_input = response_bodies[1]["input"].as_array().unwrap();
    assert_eq!(second_input.len(), 3);
    assert_eq!(second_input[0]["type"], json!("compaction"));

    let compact_bodies = compact_bodies.lock().unwrap();
    assert_eq!(compact_bodies.len(), 1);
    let compact_input = compact_bodies[0]["input"].as_array().unwrap();
    assert_eq!(compact_input.len(), 7);
    assert_eq!(compact_input.last().unwrap()["type"], json!("message"));
}

#[tokio::test]
async fn openai_responses_replays_compacted_prefix_with_retained_tool_tail() {
    let response_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let response_bodies_for_server = response_bodies.clone();
    let compact_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let compact_bodies_for_server = compact_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(move |Json(body): Json<Value>| {
                    let captured = response_bodies_for_server.clone();
                    let attempts = attempts_for_server.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                        let response = match attempt {
                            0 => openai_tool_call_response("resp_1"),
                            _ => openai_text_response("resp_2", "done"),
                        };
                        Json(response)
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(move |Json(body): Json<Value>| {
                    let captured = compact_bodies_for_server.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        Json(json!({
                            "output": [
                                { "type": "compaction", "encrypted_content": "opaque" },
                                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "recent" }] }
                            ]
                        }))
                    }
                }),
            ),
    )
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 128);

    let first = provider
        .complete_turn(provider_large_window_request_with_prompt_frame())
        .await
        .unwrap();
    let second = provider
        .complete_turn(provider_large_window_continuation_with_prompt_frame())
        .await
        .unwrap();

    let first_compaction = first
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
        .expect("post-response remote compaction diagnostics");
    assert_eq!(first_compaction.status, "compacted");
    assert_eq!(
        first_compaction.trigger_reason.as_deref(),
        Some("token_budget_pressure")
    );
    assert_eq!(first_compaction.input_items, Some(8));

    assert!(
        second
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
            .is_none(),
        "the second request should replay the compacted prefix and retained tool tail without another compact pass"
    );

    let response_bodies = response_bodies.lock().unwrap();
    assert_eq!(response_bodies.len(), 2);
    assert!(response_bodies[1].get("previous_response_id").is_none());
    let replayed_input = response_bodies[1]["input"].as_array().unwrap();
    assert_eq!(replayed_input[0]["type"], json!("compaction"));
    assert!(!response_bodies[1].to_string().contains("message 0"));
    let tool_pair_index = replayed_input
        .windows(2)
        .position(|items| {
            items[0]["type"] == json!("function_call")
                && items[1]["type"] == json!("function_call_output")
                && items[0]["call_id"] == json!("exec-1")
                && items[1]["call_id"] == json!("exec-1")
        })
        .expect("retained tool call should be followed by its tool output");
    assert!(tool_pair_index > 0);

    let compact_bodies = compact_bodies.lock().unwrap();
    assert_eq!(compact_bodies.len(), 1);
    assert_eq!(compact_bodies[0]["input"].as_array().unwrap().len(), 8);
    assert!(compact_bodies[0].to_string().contains("message 7"));
    assert!(!compact_bodies[0].to_string().contains("exec-1"));
}

#[tokio::test]
async fn openai_responses_local_shape_change_does_not_rewrite_compacted_provider_window() {
    let response_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let response_bodies_for_server = response_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(move |Json(body): Json<Value>| {
                    let captured = response_bodies_for_server.clone();
                    let attempts = attempts_for_server.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                        let response = match attempt {
                            0 => openai_text_response("resp_1", "ready"),
                            _ => openai_text_response("resp_2", "done"),
                        };
                        Json(response)
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(|Json(_body): Json<Value>| async {
                    Json(json!({
                        "output": [
                            { "type": "compaction", "encrypted_content": "opaque" }
                        ]
                    }))
                }),
            ),
    )
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_large_window_paired_request_with_prompt_frame())
        .await
        .unwrap();
    let mut changed = provider_large_window_paired_followup_with_prompt_frame();
    changed
        .prompt_frame
        .cache
        .as_mut()
        .expect("cache identity")
        .compression_epoch += 1;
    let response = provider.complete_turn(changed).await.unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("request_shape_changed")
    );
    let response_bodies = response_bodies.lock().unwrap();
    assert_eq!(response_bodies.len(), 2);
    assert!(response_bodies[1].get("previous_response_id").is_none());
    assert_eq!(response_bodies[1]["input"][0]["type"], json!("message"));
    assert_ne!(response_bodies[1]["input"][0]["type"], json!("compaction"));
}

#[tokio::test]
async fn openai_responses_does_not_reuse_without_continuation_scope() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);
    let mut initial = provider_turn_request_with_prompt_frame();
    initial.continuation_scope_id = None;
    let mut continuation = provider_continuation_request_with_prompt_frame();
    continuation.continuation_scope_id = None;
    continuation.conversation.extend([
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "exec-1".into(),
            name: "ExecCommand".into(),
            input: json!({ "cmd": "printf ok" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "exec-1".into(),
            content: "ok".into(),
            is_error: false,
            error: None,
        }]),
    ]);

    provider.complete_turn(initial).await.unwrap();
    let response = provider.complete_turn(continuation).await.unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("missing_continuation_scope")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].get("previous_response_id").is_none());
    assert!(bodies[1]["input"].as_array().unwrap().len() > 1);
}

#[tokio::test]
async fn openai_responses_scopes_incremental_state_by_continuation_scope_id() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let mut other_agent = provider_continuation_request_with_prompt_frame();
    other_agent.continuation_scope_id = ContinuationScopeId::new("other");
    let other_response = provider.complete_turn(other_agent).await.unwrap();
    let same_agent_response = provider
        .complete_turn(provider_continuation_request_with_prompt_frame())
        .await
        .unwrap();

    assert_eq!(
        other_response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("not_applicable_initial_request")
    );
    assert_eq!(
        same_agent_response
            .request_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.request_lowering_mode.as_str()),
        Some("incremental_continuation")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 3);
    assert!(bodies[1].get("previous_response_id").is_none());
    assert_eq!(bodies[2]["previous_response_id"], json!("resp_1"));
}

#[tokio::test]
async fn openai_responses_cache_key_change_preserves_lineage_after_shape_fallback() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                match attempts.fetch_add(1, Ordering::SeqCst) {
                    0 => Json(openai_tool_call_response_for("resp_1", "exec-1")),
                    1 => Json(openai_tool_call_response_for("resp_2", "exec-2")),
                    _ => Json(openai_text_response("resp_3", "done")),
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let mut changed = provider_continuation_request_with_prompt_frame();
    let changed_cache = changed.prompt_frame.cache.as_mut().unwrap();
    changed_cache.prompt_cache_key = "cache-key-v2".into();
    let fallback = provider.complete_turn(changed.clone()).await.unwrap();

    assert_eq!(
        fallback
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("request_shape_changed")
    );

    changed.conversation.extend([
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "exec-2".into(),
            name: "ExecCommand".into(),
            input: json!({ "cmd": "printf ok" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "exec-2".into(),
            content: "ok".into(),
            is_error: false,
            error: None,
        }]),
    ]);
    let resumed = provider.complete_turn(changed).await.unwrap();

    assert_eq!(
        resumed
            .request_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.request_lowering_mode.as_str()),
        Some("incremental_continuation")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["prompt_cache_key"], json!("cache-key"));
    assert_eq!(bodies[1]["prompt_cache_key"], json!("cache-key-v2"));
    assert!(bodies[1].get("previous_response_id").is_none());
    assert_eq!(bodies[2]["prompt_cache_key"], json!("cache-key-v2"));
    assert_eq!(bodies[2]["previous_response_id"], json!("resp_2"));
}

#[tokio::test]
async fn openai_responses_falls_back_when_prompt_shape_changes() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let mut changed = provider_continuation_request_with_prompt_frame();
    changed.prompt_frame.system_prompt = "changed rendered system".into();
    let response = provider.complete_turn(changed).await.unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("request_shape_changed")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].get("previous_response_id").is_none());
    assert!(bodies[1]["input"].as_array().unwrap().len() > 1);
}

#[tokio::test]
async fn openai_responses_falls_back_when_conversation_is_not_append_only() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let response = provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();

    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("conversation_not_strict_append_only")
    );
    let diagnostics = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
        .expect("incremental continuation diagnostics");
    assert_eq!(diagnostics.expected_prefix_items, Some(2));
    assert_eq!(diagnostics.first_mismatch_index, Some(1));
    assert_eq!(
        diagnostics.previous_item_type.as_deref(),
        Some("function_call")
    );
    assert_eq!(diagnostics.current_item_type, None);
    assert_eq!(diagnostics.previous_item_id.as_deref(), Some("exec-1"));
    assert_eq!(diagnostics.current_item_id, None);
    assert!(diagnostics.previous_item_hash.is_some());
    assert!(diagnostics.current_item_hash.is_none());
    assert!(diagnostics.request_shape_hash.is_some());
    assert_eq!(diagnostics.first_mismatch_path.as_deref(), Some("/1"));
    assert_eq!(
        diagnostics.mismatch_kind.as_deref(),
        Some("length_mismatch")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].get("previous_response_id").is_none());
}

#[tokio::test]
async fn openai_responses_reports_semantic_mismatch_path_for_changed_assistant_text() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                captured.lock().unwrap().push(body);
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    Json(openai_text_response("resp_1", "ready"))
                } else {
                    Json(openai_text_response("resp_2", "done"))
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 2048);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let response = provider
        .complete_turn(provider_text_followup_with_prompt_frame("changed"))
        .await
        .unwrap();

    let diagnostics = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
        .expect("incremental continuation diagnostics");
    assert_eq!(
        diagnostics.fallback_reason.as_deref(),
        Some("conversation_not_strict_append_only")
    );
    assert_eq!(diagnostics.first_mismatch_index, Some(1));
    assert_eq!(
        diagnostics.first_mismatch_path.as_deref(),
        Some("/1/content/0/text")
    );
    assert_eq!(
        diagnostics.mismatch_kind.as_deref(),
        Some("semantic_mismatch")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert!(bodies[1].get("previous_response_id").is_none());
}

#[tokio::test]
async fn openai_responses_invalidates_incremental_state_after_error_before_retry() {
    let captured_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_for_server = captured_bodies.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let captured = captured_for_server.clone();
            let attempts = attempts_for_server.clone();
            async move {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                let has_previous = body.get("previous_response_id").is_some();
                captured.lock().unwrap().push(body);
                if attempt == 0 {
                    Json(openai_tool_call_response("resp_1")).into_response()
                } else if has_previous {
                    (StatusCode::INTERNAL_SERVER_ERROR, "temporary failure").into_response()
                } else {
                    Json(openai_text_response("resp_2", "retry full")).into_response()
                }
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = single_route(
        "openai",
        "gpt-5.4",
        Arc::new(responses_provider(&fixture, 2048)),
    );

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();
    let response = provider
        .complete_turn(provider_continuation_request_with_prompt_frame())
        .await
        .unwrap();

    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(
        response
            .request_diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.incremental_continuation.as_ref())
            .and_then(|diagnostics| diagnostics.fallback_reason.as_deref()),
        Some("not_applicable_initial_request")
    );
    let bodies = captured_bodies.lock().unwrap();
    assert_eq!(bodies[1]["previous_response_id"], json!("resp_1"));
    assert!(bodies[2].get("previous_response_id").is_none());
}

#[tokio::test]
async fn openai_codex_and_codex_streaming_preview_context_retry_and_response_stream_started() {
    use crate::provider::{
        provider_error_is_context_length_exceeded, provider_error_is_http_context_length_exceeded,
        provider_transport_diagnostics,
    };

    let mut previous = provider_turn_request();
    previous
        .conversation
        .push(ConversationMessage::UserText("context ".repeat(2_000)));
    let candidate = provider_turn_request();

    // 1. OpenAiCodexProvider previews full-input CodexStreaming candidates even without max_output_tokens.
    let codex_fixture = ProviderFixture::codex();
    let codex_no_window = codex_provider(&codex_fixture, 0);
    assert!(codex_no_window
        .preview_context_retry(&previous, &candidate)
        .is_none());

    let codex = OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(
        &codex_fixture.config,
        "gpt-5.4",
        4_096,
        Some(16_384),
        codex_fixture.home.path(),
        crate::provider::transports::OpenAiCompactionPolicy {
            trigger_input_tokens: 0,
        },
        Some(holon_domain::model_values::ModelVerbosity::Low),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();
    let codex_preview = codex
        .preview_context_retry(&previous, &candidate)
        .expect("OpenAiCodexProvider must preview full-input candidates");
    assert!(codex_preview.smaller && codex_preview.fits);
    assert!(codex_preview.candidate_input_tokens < codex_preview.previous_input_tokens);
    assert_eq!(codex_preview.requested_output_tokens, 4_096);
    assert!(codex_preview.effective_output_tokens > 0);

    // 2. OpenAiProvider configured for CodexStreaming endpoint also supports preview_context_retry.
    let mut codex_streaming_fixture = ProviderFixture::openai("openai-key");
    codex_streaming_fixture.config.base_url = "https://chatgpt.com/backend-api/codex".into();
    let codex_streaming_provider =
        OpenAiProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &codex_streaming_fixture.config,
            "gpt-5.4",
            4_096,
            Some(16_384),
            codex_streaming_fixture.home.path(),
            crate::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: 0,
            },
            TEST_CLIENT_VERSION,
        )
        .unwrap();
    let streaming_preview = codex_streaming_provider
        .preview_context_retry(&previous, &candidate)
        .expect("OpenAiProvider(CodexStreaming) must preview full-input candidates");
    assert!(streaming_preview.smaller && streaming_preview.fits);

    // 3. Pre-stream HTTP 400 on CodexStreaming records response_stream_started=false.
    let http_400_url = spawn_test_server(Router::new().route(
        "/codex/responses",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                r#"{"error":{"code":"context_length_exceeded","message":"Your input exceeds the context window of this model."}}"#,
            )
        }),
    ))
    .await;
    let mut pre_stream_fixture = ProviderFixture::codex();
    pre_stream_fixture.config.base_url = http_400_url;
    let pre_stream_codex =
        OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &pre_stream_fixture.config,
            "gpt-5.4",
            4_096,
            Some(128_000),
            pre_stream_fixture.home.path(),
            crate::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: 0,
            },
            Some(holon_domain::model_values::ModelVerbosity::Low),
            true,
            TEST_CLIENT_VERSION,
        )
        .unwrap();
    let err = pre_stream_codex
        .complete_turn(provider_turn_request())
        .await
        .expect_err("HTTP 400 overflow must fail");
    assert!(provider_error_is_http_context_length_exceeded(&err));
    let diag = provider_transport_diagnostics(&err).expect("HTTP 400 must include diagnostics");
    assert_eq!(diag.status, Some(400));
    assert_eq!(diag.streaming, Some(true));
    assert_eq!(diag.response_stream_started, Some(false));

    // 4. Mid-stream HTTP 200 SSE response.failed records response_stream_started=true (fail-closed).
    let sse_failed_body = chunked_http_response(&[
        b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\"}}\n\n",
        b"data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_1\",\"status\":\"failed\",\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"Context window exceeded mid-stream.\"}}}\n\n",
    ]);
    let mid_stream_url = spawn_raw_http_server_bytes_sequence(vec![sse_failed_body]).await;
    let mut mid_stream_fixture = ProviderFixture::codex();
    mid_stream_fixture.config.base_url = mid_stream_url;
    let mid_stream_codex =
        OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &mid_stream_fixture.config,
            "gpt-5.4",
            4_096,
            Some(128_000),
            mid_stream_fixture.home.path(),
            crate::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: 0,
            },
            Some(holon_domain::model_values::ModelVerbosity::Low),
            true,
            TEST_CLIENT_VERSION,
        )
        .unwrap();
    let mid_err = mid_stream_codex
        .complete_turn(provider_turn_request())
        .await
        .expect_err("mid-stream response.failed must fail");
    assert!(provider_error_is_context_length_exceeded(&mid_err));
    assert!(!provider_error_is_http_context_length_exceeded(&mid_err));
    let mid_diag =
        provider_transport_diagnostics(&mid_err).expect("mid-stream error must carry diagnostics");
    assert_eq!(mid_diag.response_stream_started, Some(true));

    // 5. Pre-stream HTTP 413 with explicit context overflow also records response_stream_started=false.
    let http_413_url = spawn_test_server(Router::new().route(
        "/codex/responses",
        post(|| async {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                r#"{"error":{"code":"context_length_exceeded","message":"Your input exceeds the context window of this model."}}"#,
            )
        }),
    ))
    .await;
    let mut fixture_413 = ProviderFixture::codex();
    fixture_413.config.base_url = http_413_url;
    let codex_413 =
        OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &fixture_413.config,
            "gpt-5.4",
            4_096,
            Some(128_000),
            fixture_413.home.path(),
            crate::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: 0,
            },
            Some(holon_domain::model_values::ModelVerbosity::Low),
            true,
            TEST_CLIENT_VERSION,
        )
        .unwrap();
    let err_413 = codex_413
        .complete_turn(provider_turn_request())
        .await
        .expect_err("HTTP 413 overflow must fail");
    assert!(provider_error_is_http_context_length_exceeded(&err_413));
    let diag_413 = provider_transport_diagnostics(&err_413).expect("HTTP 413 diagnostics");
    assert_eq!(diag_413.status, Some(413));
    assert_eq!(diag_413.streaming, Some(true));
    assert_eq!(diag_413.response_stream_started, Some(false));
}

#[tokio::test]
async fn openai_responses_compact_reports_remote_window_effective_tokens_and_window_state() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_server = attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(move || {
                    let attempts = attempts_for_server.clone();
                    async move {
                        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                        match attempt {
                            0 => Json(openai_tool_call_response("resp_1")),
                            _ => Json(openai_text_response("resp_2", "done")),
                        }
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(|| async {
                    Json(json!({
                        "output": [
                            { "type": "compaction", "encrypted_content": "opaque" },
                            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "recent" }] }
                        ]
                    }))
                }),
            ),
    )
    .await;

    let mut fixture = ProviderFixture::openai("openai-key");
    fixture.config.base_url = base_url;
    let provider = responses_provider(&fixture, 128);
    let scope = ContinuationScopeId::new("default").unwrap();
    assert!(provider.remote_compaction_window_state(&scope).is_none());

    let first = provider
        .complete_turn(provider_large_window_request_with_prompt_frame())
        .await
        .unwrap();
    let first_compaction = first
        .request_diagnostics
        .as_ref()
        .and_then(|d| d.openai_remote_compaction.as_ref())
        .expect("post-response remote compaction diagnostics");
    assert_eq!(first_compaction.status, "compacted");
    let reported_tokens = first_compaction
        .remote_window_effective_tokens
        .expect("compacted diagnostics must report remote_window_effective_tokens");
    assert!(reported_tokens > 0);

    let window_state = provider
        .remote_compaction_window_state(&scope)
        .expect("active compacted provider window must report state");
    assert!(window_state.active);
    assert!(window_state.compacted);
    assert_eq!(window_state.effective_input_tokens, Some(reported_tokens));

    // Explicit reset clears the continuation window cleanly.
    provider.reset_remote_continuation_state(&scope);
    assert!(provider.remote_compaction_window_state(&scope).is_none());
}

#[tokio::test]
async fn openai_responses_compact_404_and_501_negative_cache_persists_across_provider_instances() {
    for status in [StatusCode::NOT_FOUND, StatusCode::NOT_IMPLEMENTED] {
        let compact_hits = Arc::new(AtomicUsize::new(0));
        let compact_hits_for_server = compact_hits.clone();
        let base_url = spawn_test_server(
            Router::new()
                .route(
                    "/responses",
                    post(|| async { Json(openai_tool_call_response("resp_1")) }),
                )
                .route(
                    "/responses/compact",
                    post(move || {
                        let compact_hits = compact_hits_for_server.clone();
                        async move {
                            compact_hits.fetch_add(1, Ordering::SeqCst);
                            (
                                status,
                                Json(json!({
                                    "error": {
                                        "message": "compact endpoint unsupported",
                                        "type": "invalid_request_error"
                                    }
                                })),
                            )
                        }
                    }),
                ),
        )
        .await;

        let mut fixture = ProviderFixture::openai(&unique_test_credential("openai-key"));
        fixture.config.base_url = base_url;
        let scope = ContinuationScopeId::new("default").unwrap();

        // Turn 1 provider instance triggers /responses/compact and receives 404/501.
        let turn1_provider = responses_provider(&fixture, 128);
        let turn1 = turn1_provider
            .complete_turn(provider_large_window_request_with_prompt_frame())
            .await
            .unwrap();
        let diag1 = turn1
            .request_diagnostics
            .as_ref()
            .and_then(|d| d.openai_remote_compaction.as_ref())
            .expect("first turn must record unsupported_endpoint diagnostics");
        assert_eq!(diag1.status, "unsupported_endpoint");
        assert_eq!(diag1.http_status, Some(status.as_u16()));
        assert_eq!(compact_hits.load(Ordering::SeqCst), 1);
        assert!(
            turn1_provider
                .remote_compaction_window_state(&scope)
                .is_none(),
            "negatively cached route must report remote compaction inactive"
        );

        // Turn 2 builds a brand-new provider instance in the same process for the same route.
        let turn2_provider = responses_provider(&fixture, 128);
        let turn2 = turn2_provider
            .complete_turn(provider_large_window_request_with_prompt_frame())
            .await
            .unwrap();
        let diag2 = turn2
            .request_diagnostics
            .as_ref()
            .and_then(|d| d.openai_remote_compaction.as_ref())
            .expect("second turn must short-circuit via process-wide negative cache");
        assert_eq!(diag2.status, "skipped_unsupported_endpoint");
        assert_eq!(diag2.http_status, Some(status.as_u16()));
        assert_eq!(
            compact_hits.load(Ordering::SeqCst),
            1,
            "subsequent turn on negatively cached route must not send another /compact request"
        );
        assert!(turn2_provider
            .remote_compaction_window_state(&scope)
            .is_none());

        // Different model on the same base_url/key must NOT be poisoned by model A's 404/501.
        let other_model_provider =
            OpenAiProvider::from_runtime_config_with_compaction_policy_and_context_window(
                &fixture.config,
                "gpt-5.4-mini",
                256,
                None,
                fixture.home.path(),
                crate::provider::transports::OpenAiCompactionPolicy {
                    trigger_input_tokens: 128,
                },
                TEST_CLIENT_VERSION,
            )
            .unwrap();
        let other_model_turn = other_model_provider
            .complete_turn(provider_large_window_request_with_prompt_frame())
            .await
            .unwrap();
        let other_model_diag = other_model_turn
            .request_diagnostics
            .as_ref()
            .and_then(|d| d.openai_remote_compaction.as_ref())
            .expect("distinct model should probe independently");
        assert_eq!(other_model_diag.status, "unsupported_endpoint");
        assert_eq!(compact_hits.load(Ordering::SeqCst), 2);

        // Different API key on the same base_url/model must NOT be poisoned either.
        let mut other_key_fixture =
            ProviderFixture::openai(&unique_test_credential("other-openai-key"));
        other_key_fixture.config.base_url = fixture.config.base_url.clone();
        let other_key_provider = responses_provider(&other_key_fixture, 128);
        let other_key_turn = other_key_provider
            .complete_turn(provider_large_window_request_with_prompt_frame())
            .await
            .unwrap();
        let other_key_diag = other_key_turn
            .request_diagnostics
            .as_ref()
            .and_then(|d| d.openai_remote_compaction.as_ref())
            .expect("distinct credential scope should probe independently");
        assert_eq!(other_key_diag.status, "unsupported_endpoint");
        assert_eq!(compact_hits.load(Ordering::SeqCst), 3);
    }
}

#[derive(Debug)]
struct AlwaysAllowDispatchGuard;

impl crate::provider::ProviderDispatchGuard for AlwaysAllowDispatchGuard {
    fn before_dispatch(&self) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn openai_responses_presend_compact_501_with_dispatch_guard_degrades_and_caches() {
    let compact_hits = Arc::new(AtomicUsize::new(0));
    let compact_hits_srv = compact_hits.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = attempts.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(move || {
                    let attempts = attempts_srv.clone();
                    async move {
                        let idx = attempts.fetch_add(1, Ordering::SeqCst);
                        match idx {
                            0 => Json(json!({
                                "id": "resp_1",
                                "status": "completed",
                                "usage": { "input_tokens": 50, "output_tokens": 10 },
                                "output": [
                                    {
                                        "type": "function_call",
                                        "call_id": "exec-1",
                                        "name": "ExecCommand",
                                        "arguments": "{\"cmd\":\"printf ok\"}"
                                    }
                                ]
                            })),
                            _ => Json(openai_text_response(
                                "resp_2",
                                "completed after 501 degrade",
                            )),
                        }
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(move || {
                    let compact_hits = compact_hits_srv.clone();
                    async move {
                        compact_hits.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::NOT_IMPLEMENTED,
                            Json(json!({
                                "error": {
                                    "message": "compact endpoint not implemented",
                                    "type": "server_error"
                                }
                            })),
                        )
                    }
                }),
            ),
    )
    .await;

    let mut fixture = ProviderFixture::openai(&unique_test_credential("openai-guard-501-key"));
    fixture.config.base_url = base_url;
    let scope = ContinuationScopeId::new("default").unwrap();
    // High enough that Round 1 (50 tokens) does not post-response compact,
    // low enough that Round 2 pre-send estimated tokens trigger /responses/compact.
    let provider = responses_provider(&fixture, 128);

    let mut req1 = provider_large_window_request_with_prompt_frame();
    req1.dispatch_guard = Some(Arc::new(AlwaysAllowDispatchGuard));
    let _ = provider.complete_turn(req1).await.unwrap();
    assert_eq!(compact_hits.load(Ordering::SeqCst), 0);

    // Round 2 triggers pre-send /responses/compact WITH dispatch_guard=Some(...).
    // HTTP 501 must record negative cache and degrade rather than failing the main request.
    let mut req2 = provider_large_window_continuation_with_prompt_frame();
    req2.dispatch_guard = Some(Arc::new(AlwaysAllowDispatchGuard));
    let turn2 = provider
        .complete_turn(req2)
        .await
        .expect("pre-send 501 with dispatch_guard must degrade instead of failing main turn");
    let diag2 = turn2
        .request_diagnostics
        .as_ref()
        .and_then(|d| d.openai_remote_compaction.as_ref())
        .expect("pre-send 501 must record unsupported_endpoint diagnostics");
    assert_eq!(diag2.status, "unsupported_endpoint");
    assert_eq!(diag2.http_status, Some(501));
    assert_eq!(compact_hits.load(Ordering::SeqCst), 1);
    assert!(
        provider.remote_compaction_window_state(&scope).is_none(),
        "cached 501 route must report remote compaction inactive"
    );
}

#[tokio::test]
async fn openai_responses_zero_trigger_disables_both_state_and_compaction() {
    let compact_hits = Arc::new(AtomicUsize::new(0));
    let compact_hits_srv = compact_hits.clone();
    let base_url = spawn_test_server(
        Router::new()
            .route(
                "/responses",
                post(|| async { Json(openai_tool_call_response("resp_1")) }),
            )
            .route(
                "/responses/compact",
                post(move || {
                    let compact_hits = compact_hits_srv.clone();
                    async move {
                        compact_hits.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "output": [] }))
                    }
                }),
            ),
    )
    .await;

    let mut fixture = ProviderFixture::openai("openai-zero-trigger-key");
    fixture.config.base_url = base_url;
    let scope = ContinuationScopeId::new("default").unwrap();
    let provider = responses_provider(&fixture, 0);

    let turn1 = provider
        .complete_turn(provider_large_window_request_with_prompt_frame())
        .await
        .unwrap();
    assert!(turn1
        .request_diagnostics
        .as_ref()
        .and_then(|d| d.openai_remote_compaction.as_ref())
        .is_none());
    assert!(provider.remote_compaction_window_state(&scope).is_none());

    let turn2 = provider
        .complete_turn(provider_large_window_continuation_with_prompt_frame())
        .await
        .unwrap();
    assert!(turn2
        .request_diagnostics
        .as_ref()
        .and_then(|d| d.openai_remote_compaction.as_ref())
        .is_none());
    assert_eq!(compact_hits.load(Ordering::SeqCst), 0);
}
