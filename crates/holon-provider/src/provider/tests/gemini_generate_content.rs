//! Gemini GenerateContent wire request tests.

use std::sync::{Arc, Mutex};

use super::support::*;
use super::*;
use crate::provider::{
    budget::estimate_context_budget,
    provider_error_code, provider_error_is_context_length_exceeded,
    provider_error_is_http_context_length_exceeded, provider_transport_diagnostics,
    retry::{classify_provider_error, ProviderFailureKind, RetryDisposition},
    AgentProvider, ModelToolCallKind, ProviderBlockData, ProviderImageData,
    ProviderNativeSearchOutcome, ProviderNativeWebSearchKind, ProviderNativeWebSearchRequest,
};
use axum::{routing::post, Json, Router};
use base64::Engine;
use serde_json::{json, Value};

fn gemini_image_fixture(format: image::ImageFormat) -> (String, ProviderImageData) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image");
    image::RgbImage::from_pixel(2, 1, image::Rgb([24, 64, 128]))
        .save_with_format(&path, format)
        .unwrap();
    let bytes = std::fs::read(path).unwrap();
    let mime = format.to_mime_type();
    (
        mime.to_owned(),
        base64::engine::general_purpose::STANDARD
            .encode(bytes)
            .into(),
    )
}

async fn capture_gemini_request(request: ProviderTurnRequest) -> (Value, ProviderTurnResponse) {
    let (body, response) = gemini_request_with_budget(request, None, 8192).await;
    (
        body.expect("server should capture request body"),
        response.unwrap(),
    )
}

async fn gemini_request_with_budget(
    request: ProviderTurnRequest,
    context_window_tokens: Option<usize>,
    max_output_tokens: u32,
) -> (Option<Value>, anyhow::Result<ProviderTurnResponse>) {
    let captured_body = Arc::new(Mutex::new(None::<Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url =
        spawn_test_server(Router::new().fallback(post(move |Json(body): Json<Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [{ "text": "ok" }]
                        },
                        "finishReason": "STOP"
                    }],
                    "usageMetadata": {
                        "promptTokenCount": 4,
                        "candidatesTokenCount": 1
                    }
                }))
            }
        })))
        .await;
    let mut fixture = ProviderFixture::gemini("gemini-key");
    let provider_config = &mut fixture.config;
    provider_config.base_url = base_url;
    let provider = GeminiProvider::from_runtime_config_with_context_window(
        provider_config,
        "gemini-3-pro",
        max_output_tokens,
        context_window_tokens,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let response = provider.complete_turn(request).await;

    let body = captured_body.lock().unwrap().clone();
    (body, response)
}

fn text_occurrences(value: &Value, expected: &str) -> usize {
    match value {
        Value::String(text) => usize::from(text == expected),
        Value::Array(values) => values
            .iter()
            .map(|value| text_occurrences(value, expected))
            .sum(),
        Value::Object(values) => values
            .values()
            .map(|value| text_occurrences(value, expected))
            .sum(),
        _ => 0,
    }
}

#[tokio::test]
async fn gemini_request_lowers_json_schema_response_format_with_image() {
    let (media_type, data_base64) = gemini_image_fixture(image::ImageFormat::Png);
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["type", "summary", "uncertainties"],
        "properties": {
            "type": { "type": "string", "const": "visual_observation" },
            "summary": { "type": "string" },
            "uncertainties": { "type": "array", "items": { "type": "string" } }
        }
    });
    let mut request = ProviderTurnRequest::plain(
        "Return a visual observation as JSON.",
        vec![ConversationMessage::UserImage {
            prompt: "Describe the image.".into(),
            media_type: media_type.clone(),
            data_base64: data_base64.clone(),
            optional_history: false,
        }],
        Vec::new(),
    );
    request.response_format = Some(crate::provider::ProviderResponseFormatRequest::JsonSchema(
        crate::provider::ProviderJsonSchemaResponseFormat {
            name: "visual_observation_v1".into(),
            schema: schema.clone(),
            strict: true,
        },
    ));

    let (body, response) = capture_gemini_request(request).await;

    assert_eq!(
        body["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(body["generationConfig"]["responseJsonSchema"], schema);
    assert!(body["generationConfig"].get("responseSchema").is_none());
    assert!(body.get("response_format").is_none());
    assert_eq!(
        body["contents"][0]["parts"][0]["text"],
        "Describe the image."
    );
    assert_eq!(
        body["contents"][0]["parts"][1]["inlineData"],
        json!({ "mimeType": media_type, "data": data_base64 })
    );
    let diagnostics = response
        .request_diagnostics
        .unwrap()
        .response_format
        .expect("Gemini JSON schema response format diagnostics");
    assert!(diagnostics.requested);
    assert!(diagnostics.lowered);
    assert_eq!(diagnostics.format_type, "json_schema");
    assert_eq!(
        diagnostics.schema_name.as_deref(),
        Some("visual_observation_v1")
    );
    assert!(diagnostics.fallback_reason.is_none());
}

#[tokio::test]
async fn gemini_request_emits_each_prompt_section_once() {
    let mut request = provider_turn_request_with_prompt_frame();
    request
        .conversation
        .push(ConversationMessage::UserText("current input".into()));

    let (body, response) = capture_gemini_request(request).await;

    assert!(body["generationConfig"].get("responseMimeType").is_none());
    assert!(body["generationConfig"].get("responseJsonSchema").is_none());
    assert!(response
        .request_diagnostics
        .as_ref()
        .unwrap()
        .response_format
        .is_none());
    let timeline = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.transport_timeline.as_ref())
        .expect("Gemini transport timeline");
    assert!(!timeline.streaming);
    assert!(timeline.request_started_at <= timeline.response_headers_at);
    assert!(
        timeline.response_headers_at
            <= timeline
                .response_body_completed_at
                .expect("Gemini response body completion")
    );
    assert!(
        timeline
            .response_body_completed_at
            .expect("Gemini response body completion")
            <= timeline.parse_completed_at
    );

    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        json!("stable system")
    );
    assert_eq!(
        body["contents"][0]["parts"][0]["text"],
        json!("agent context")
    );
    assert_eq!(
        body["contents"][1]["parts"][0]["text"],
        json!("current input")
    );
    assert_eq!(text_occurrences(&body, "stable system"), 1);
    assert_eq!(text_occurrences(&body, "agent context"), 1);
    assert_eq!(text_occurrences(&body, "current input"), 1);
    assert_eq!(text_occurrences(&body, "rendered system"), 0);
}

#[tokio::test]
async fn gemini_continuation_preserves_history_without_repeating_prompt_sections() {
    let (body, _) = capture_gemini_request(provider_continuation_request_with_prompt_frame()).await;

    assert_eq!(text_occurrences(&body, "stable system"), 1);
    assert_eq!(text_occurrences(&body, "agent context"), 1);
    assert_eq!(
        body["contents"][1]["parts"][0]["functionCall"]["name"],
        json!("ExecCommand")
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["response"]["content"],
        json!("ok")
    );
}

#[tokio::test]
async fn gemini_request_falls_back_to_rendered_system_without_structured_blocks() {
    let (body, _) = capture_gemini_request(ProviderTurnRequest::plain(
        "fallback system",
        vec![ConversationMessage::UserText("current input".into())],
        Vec::new(),
    ))
    .await;

    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        json!("fallback system")
    );
    assert_eq!(text_occurrences(&body, "fallback system"), 1);
    assert_eq!(text_occurrences(&body, "current input"), 1);
}

#[tokio::test]
async fn gemini_output_is_clamped_on_the_wire_to_the_remaining_context() {
    let request = ProviderTurnRequest::plain(
        &"x".repeat(24_000),
        vec![ConversationMessage::UserText("continue".into())],
        Vec::new(),
    );
    let (body, response) = gemini_request_with_budget(request, Some(16_384), 8192).await;
    response.unwrap();
    let body = body.unwrap();
    let effective = body["generationConfig"]["maxOutputTokens"]
        .as_u64()
        .unwrap() as u32;
    assert!(effective > 1);
    assert!(effective < 8192);
    let budget = estimate_context_budget(
        Some(16_384),
        effective,
        &body,
        &["generationConfig.maxOutputTokens"],
    )
    .unwrap();
    assert_eq!(budget.overflow_tokens(), 0);
}

#[tokio::test]
async fn gemini_unknown_context_preserves_the_configured_output_limit() {
    let (body, response) = gemini_request_with_budget(
        ProviderTurnRequest::plain("short", Vec::new(), Vec::new()),
        None,
        65_536,
    )
    .await;
    response.unwrap();
    assert_eq!(body.unwrap()["generationConfig"]["maxOutputTokens"], 65_536);
}

#[tokio::test]
async fn gemini_context_preflight_counts_system_text_and_tool_json_before_http() {
    for large_tool in [false, true] {
        let system = if large_tool {
            "short".to_string()
        } else {
            "x".repeat(40_000)
        };
        let request = ProviderTurnRequest::plain(
            &system,
            vec![ConversationMessage::UserText("continue".into())],
            if large_tool {
                vec![ToolSpec {
                    name: "Example".into(),
                    description: "tool".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {"text": {"type": "string", "description": "x".repeat(40_000)}}
                    }),
                    freeform_grammar: None,
                }]
            } else {
                Vec::new()
            },
        );
        let (body, response) = gemini_request_with_budget(request, Some(8192), 8192).await;
        let error = response.expect_err("oversized final payload must not be sent");
        assert!(body.is_none());
        assert_eq!(provider_error_code(&error), Some("context_length_exceeded"));
        assert!(provider_error_is_context_length_exceeded(&error));
        assert!(!provider_error_is_http_context_length_exceeded(&error));
        let classification = classify_provider_error(&error);
        assert_eq!(classification.kind, ProviderFailureKind::ContractError);
        assert_eq!(classification.disposition, RetryDisposition::FailFast);
        let diagnostics = provider_transport_diagnostics(&error).unwrap();
        assert_eq!(diagnostics.stage, "request_preflight");
        assert_eq!(diagnostics.status, None);
        assert_eq!(diagnostics.provider.as_deref(), Some("gemini"));
        let budget = diagnostics.context_budget.as_ref().unwrap();
        assert!(budget.estimated_input_tokens > 10_000);
        assert_eq!(budget.estimated_text_tokens, budget.estimated_input_tokens);
        assert_eq!(budget.image_reserve_tokens, 0);
        assert_eq!(budget.image_count, 0);
        assert_eq!(budget.inline_image_base64_bytes, 0);
        assert_eq!(budget.estimated_inline_image_decoded_bytes, 0);
        assert_eq!(budget.requested_output_tokens, 1);
        assert_eq!(budget.context_window_tokens, 8192);
        assert!(budget.overflow_tokens > 0);
        assert!(!serde_json::to_string(diagnostics)
            .unwrap()
            .contains("gemini-key"));
    }
}

#[tokio::test]
async fn gemini_http_400_context_rejection_retains_non_streaming_status_metadata() {
    let base_url = spawn_test_server(Router::new().fallback(post(|| async {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": {
                "code": 400,
                "status": "INVALID_ARGUMENT",
                "message": "The input exceeds the maximum context length."
            }})),
        )
    })))
    .await;
    let mut fixture = ProviderFixture::gemini("gemini-key");
    fixture.config.base_url = base_url;
    let provider = GeminiProvider::from_runtime_config(
        &fixture.config,
        "gemini-3-pro",
        8192,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let error = provider
        .complete_turn(ProviderTurnRequest::plain(
            "",
            vec![ConversationMessage::UserText("test".into())],
            Vec::new(),
        ))
        .await
        .unwrap_err();
    assert!(provider_error_is_context_length_exceeded(&error));
    assert!(provider_error_is_http_context_length_exceeded(&error));
    let diagnostics = provider_transport_diagnostics(&error).unwrap();
    assert_eq!(diagnostics.stage, "response_status");
    assert_eq!(diagnostics.status, Some(400));
    assert_eq!(diagnostics.streaming, Some(false));
}

#[tokio::test]
async fn gemini_request_lowers_png_jpeg_and_image_only_turns() {
    for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
        for prompt in ["inspect this", ""] {
            for optional_history in [false, true] {
                let (media_type, data_base64) = gemini_image_fixture(format);
                let (body, _) = capture_gemini_request(ProviderTurnRequest::plain(
                    "system",
                    vec![ConversationMessage::UserImage {
                        prompt: prompt.into(),
                        media_type: media_type.clone(),
                        data_base64: data_base64.clone(),
                        optional_history,
                    }],
                    Vec::new(),
                ))
                .await;
                let parts = body["contents"][0]["parts"].as_array().unwrap();
                assert_eq!(parts.len(), if prompt.is_empty() { 1 } else { 2 });
                if !prompt.is_empty() {
                    assert_eq!(parts[0], json!({"text": prompt}));
                }
                assert_eq!(
                    parts.last().unwrap(),
                    &json!({"inlineData": {"mimeType": media_type, "data": data_base64}})
                );
                assert!(!body.to_string().contains("image input omitted"));
            }
        }
    }
}

#[tokio::test]
async fn gemini_required_unsupported_images_fail_fast_instead_of_becoming_text_only() {
    for prompt in ["inspect this", ""] {
        let (body, response) = gemini_request_with_budget(
            ProviderTurnRequest::plain(
                "system",
                vec![ConversationMessage::UserImage {
                    prompt: prompt.into(),
                    media_type: "application/pdf".into(),
                    data_base64: String::from("sensitive-image-data").into(),
                    optional_history: false,
                }],
                Vec::new(),
            ),
            None,
            8192,
        )
        .await;
        let error = response.expect_err("required images cannot be silently discarded");
        assert!(body.is_none());
        assert_eq!(provider_error_code(&error), Some("image_input_invalid"));
        assert_eq!(
            classify_provider_error(&error).disposition,
            RetryDisposition::FailFast
        );
        assert_eq!(
            provider_transport_diagnostics(&error).unwrap().stage,
            "request_preflight"
        );
        assert!(!error.to_string().contains("sensitive-image-data"));
    }
}

#[tokio::test]
async fn gemini_request_preserves_image_text_and_tool_history_order() {
    let (png_type, png_data) = gemini_image_fixture(image::ImageFormat::Png);
    let (jpeg_type, jpeg_data) = gemini_image_fixture(image::ImageFormat::Jpeg);
    let (body, _) = capture_gemini_request(ProviderTurnRequest::plain(
        "system",
        vec![
            ConversationMessage::UserText("before".into()),
            ConversationMessage::UserImage {
                prompt: "first image".into(),
                media_type: png_type.clone(),
                data_base64: png_data.clone(),
                optional_history: false,
            },
            ConversationMessage::UserText("between".into()),
            ConversationMessage::UserImage {
                prompt: String::new(),
                media_type: jpeg_type.clone(),
                data_base64: jpeg_data.clone(),
                optional_history: false,
            },
            ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
                id: "ProbeTool__holon_gemini_call_0".into(),
                name: "ProbeTool".into(),
                input: json!({"inspect": true}),
                kind: ModelToolCallKind::Function,
                provider_data: Some(ProviderBlockData {
                    format: "gemini.function_call".into(),
                    payload: json!({"thoughtSignature": "opaque-signature"}),
                }),
            }]),
            ConversationMessage::UserToolResults(vec![ToolResultBlock {
                tool_use_id: "ProbeTool__holon_gemini_call_0".into(),
                content: "tool result".into(),
                is_error: false,
                error: None,
            }]),
            ConversationMessage::UserText("after".into()),
        ],
        vec![ToolSpec {
            name: "ProbeTool".into(),
            description: "inspect an image".into(),
            input_schema: json!({"type": "object", "properties": {}}),
            freeform_grammar: None,
        }],
    ))
    .await;
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 7);
    assert_eq!(contents[0]["parts"], json!([{"text": "before"}]));
    assert_eq!(
        contents[1]["parts"],
        json!([
            {"text": "first image"},
            {"inlineData": {"mimeType": png_type, "data": png_data}}
        ])
    );
    assert_eq!(contents[2]["parts"], json!([{"text": "between"}]));
    assert_eq!(
        contents[3]["parts"],
        json!([{"inlineData": {"mimeType": jpeg_type, "data": jpeg_data}}])
    );
    assert_eq!(contents[4]["role"], "model");
    assert_eq!(
        contents[4]["parts"],
        json!([{
            "functionCall": {"name": "ProbeTool", "args": {"inspect": true}},
            "thoughtSignature": "opaque-signature"
        }])
    );
    assert_eq!(
        contents[5]["parts"],
        json!([{"functionResponse": {
            "name": "ProbeTool",
            "response": {"content": "tool result", "is_error": false}
        }}])
    );
    assert_eq!(contents[6]["parts"], json!([{"text": "after"}]));
    assert_eq!(
        body["tools"][0]["function_declarations"][0]["name"],
        "ProbeTool"
    );
}

#[tokio::test]
async fn gemini_required_invalid_images_fail_fast_without_leaking_payloads() {
    for (media_type, data_base64) in [
        ("image/png", ""),
        ("application/pdf", "sensitive-image-data"),
    ] {
        for prompt in ["inspect this", ""] {
            let (body, response) = gemini_request_with_budget(
                ProviderTurnRequest::plain(
                    "system",
                    vec![ConversationMessage::UserImage {
                        prompt: prompt.into(),
                        media_type: media_type.into(),
                        data_base64: String::from(data_base64).into(),
                        optional_history: false,
                    }],
                    Vec::new(),
                ),
                None,
                8192,
            )
            .await;
            let error = response.expect_err("required images cannot be silently discarded");
            assert!(body.is_none());
            assert_eq!(provider_error_code(&error), Some("image_input_invalid"));
            assert_eq!(
                classify_provider_error(&error).disposition,
                RetryDisposition::FailFast
            );
            assert_eq!(
                provider_transport_diagnostics(&error).unwrap().stage,
                "request_preflight"
            );
            assert!(!error.to_string().contains("sensitive-image-data"));
        }
    }
}

#[tokio::test]
async fn gemini_required_oversized_image_is_rejected_before_http() {
    let max_bytes = image_delivery::MAX_VIEW_IMAGE_BYTES as usize;
    let (body, response) = gemini_request_with_budget(
        ProviderTurnRequest::plain(
            "system",
            vec![ConversationMessage::UserImage {
                prompt: "inspect this".into(),
                media_type: "image/png".into(),
                data_base64: "A".repeat(max_bytes.div_ceil(3) * 4 + 4).into(),
                optional_history: false,
            }],
            Vec::new(),
        ),
        None,
        8192,
    )
    .await;
    assert!(body.is_none());
    let error = response.expect_err("oversized image must not be sent");
    assert_eq!(provider_error_code(&error), Some("image_input_invalid"));
    assert_eq!(
        classify_provider_error(&error).disposition,
        RetryDisposition::FailFast
    );
}

#[tokio::test]
async fn gemini_optional_invalid_history_is_explicitly_omitted() {
    let (body, _) = capture_gemini_request(ProviderTurnRequest::plain(
        "system",
        vec![ConversationMessage::UserImage {
            prompt: "historical image".into(),
            media_type: "application/pdf".into(),
            data_base64: String::from("sensitive-image-data").into(),
            optional_history: true,
        }],
        Vec::new(),
    ))
    .await;
    let serialized = body.to_string();
    assert!(serialized.contains("image input omitted"));
    assert!(!serialized.contains("sensitive-image-data"));
    assert!(!serialized.contains("inlineData"));
}

fn gemini_google_search_request() -> ProviderTurnRequest {
    let mut request = ProviderTurnRequest::plain(
        "search",
        vec![ConversationMessage::UserText("fixture query".into())],
        Vec::new(),
    );
    request.native_web_search = Some(ProviderNativeWebSearchRequest {
        kind: ProviderNativeWebSearchKind::Gemini,
        provider_id: "gemini".into(),
        provider_model_ref: "gemini/gemini-3-pro".into(),
        advertised_tool_type: "google_search".into(),
        backend_kind: "gemini_web_search".into(),
        max_results: Some(5),
    });
    request
}

#[tokio::test]
async fn gemini_request_mounts_google_search_grounding_tool() {
    let (body, response) = capture_gemini_request(gemini_google_search_request()).await;
    let tools = body["tools"].as_array().expect("tools must be an array");
    assert!(
        tools.iter().any(|tool| tool.get("google_search").is_some()),
        "wire tools must carry the google_search grounding tool: {tools:?}"
    );
    assert!(
        body.get("tool_config").is_none(),
        "google_search without function tools must not set tool_config: {body:?}"
    );
    let diagnostics = response
        .request_diagnostics
        .expect("gemini responses include diagnostics");
    let native = diagnostics
        .native_web_search
        .expect("native search diagnostics must be attached");
    assert!(native.lowered);
    assert_eq!(native.advertised_tool_type, "google_search");
}

fn gemini_mixed_tools_request() -> ProviderTurnRequest {
    let mut request = ProviderTurnRequest::plain(
        "search",
        vec![ConversationMessage::UserText("fixture query".into())],
        vec![ToolSpec {
            name: "ProbeTool".into(),
            description: "inspect a fixture".into(),
            input_schema: json!({"type": "object", "properties": {}}),
            freeform_grammar: None,
        }],
    );
    request.native_web_search = Some(ProviderNativeWebSearchRequest {
        kind: ProviderNativeWebSearchKind::Gemini,
        provider_id: "gemini".into(),
        provider_model_ref: "gemini/gemini-3-pro".into(),
        advertised_tool_type: "google_search".into(),
        backend_kind: "gemini_web_search".into(),
        max_results: Some(5),
    });
    request
}

#[tokio::test]
async fn gemini_request_opts_in_to_server_side_tool_invocations_for_mixed_tools() {
    let (body, _) = capture_gemini_request(gemini_mixed_tools_request()).await;
    let tools = body["tools"].as_array().expect("tools must be an array");
    assert!(
        tools
            .iter()
            .any(|tool| tool.get("function_declarations").is_some()),
        "mixed wire tools must carry function declarations: {tools:?}"
    );
    assert!(
        tools.iter().any(|tool| tool.get("google_search").is_some()),
        "mixed wire tools must carry the google_search grounding tool: {tools:?}"
    );
    assert_eq!(
        body["tool_config"]["include_server_side_tool_invocations"], true,
        "mixed tools must opt in to server-side tool invocations: {body:?}"
    );
}

#[tokio::test]
async fn gemini_request_omits_tool_config_for_function_tools_alone() {
    let (body, _) = capture_gemini_request(ProviderTurnRequest::plain(
        "system",
        vec![ConversationMessage::UserText("fixture query".into())],
        vec![ToolSpec {
            name: "ProbeTool".into(),
            description: "inspect a fixture".into(),
            input_schema: json!({"type": "object", "properties": {}}),
            freeform_grammar: None,
        }],
    ))
    .await;
    let tools = body["tools"].as_array().expect("tools must be an array");
    assert!(
        tools
            .iter()
            .any(|tool| tool.get("function_declarations").is_some()),
        "wire tools must carry function declarations: {tools:?}"
    );
    assert!(
        body.get("tool_config").is_none(),
        "function tools without a built-in tool must not set tool_config: {body:?}"
    );
}

#[tokio::test]
async fn gemini_native_web_search_sends_query_and_maps_grounding_citations() {
    let captured_body = Arc::new(Mutex::new(None::<Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url =
        spawn_test_server(Router::new().fallback(post(move |Json(body): Json<Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [{ "text": "grounded answer" }]
                        },
                        "finishReason": "STOP",
                        "groundingMetadata": {
                            "webSearchQueries": ["fixture query"],
                            "groundingChunks": [
                                { "web": { "uri": "https://example.test/first", "title": "First" } },
                                { "web": { "uri": "https://example.test/second" } }
                            ]
                        }
                    }],
                    "usageMetadata": {
                        "promptTokenCount": 4,
                        "candidatesTokenCount": 6
                    }
                }))
            }
        })))
        .await;
    let mut fixture = ProviderFixture::gemini("gemini-key");
    fixture.config.base_url = base_url;
    fixture.config.builtin_web_search = Some(crate::config::ProviderBuiltinWebSearchConfig {
        enabled: true,
        kind: ProviderNativeWebSearchKind::Gemini,
        advertised_tool_type: "google_search".into(),
        backend_kind: "gemini_web_search".into(),
    });
    let provider = GeminiProvider::from_runtime_config(
        &fixture.config,
        "gemini-3-pro",
        1024,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let capability = provider
        .builtin_web_search()
        .expect("configured builtin web search must be exposed");
    assert_eq!(capability.kind, ProviderNativeWebSearchKind::Gemini);
    assert_eq!(capability.provider_transport, "gemini_generate_content");
    assert_eq!(capability.advertised_tool_type, "google_search");
    assert_eq!(capability.backend_kind, "gemini_web_search");

    let outcome: ProviderNativeSearchOutcome = provider
        .native_web_search(
            ProviderNativeWebSearchRequest {
                kind: ProviderNativeWebSearchKind::Gemini,
                provider_id: "gemini".into(),
                provider_model_ref: "gemini/gemini-3-pro".into(),
                advertised_tool_type: "google_search".into(),
                backend_kind: "gemini_web_search".into(),
                max_results: Some(5),
            },
            "fixture query",
        )
        .await
        .expect("standalone gemini native search must succeed");
    assert!(outcome.search_executed);
    assert_eq!(outcome.citations.len(), 2);
    assert_eq!(outcome.citations[0].url, "https://example.test/first");
    assert_eq!(outcome.citations[0].title.as_deref(), Some("First"));
    assert_eq!(outcome.citations[1].url, "https://example.test/second");
    assert_eq!(outcome.citations[1].title, None);

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture the request body");
    let tools = body["tools"].as_array().expect("tools must be an array");
    assert!(
        tools.iter().any(|tool| tool.get("google_search").is_some()),
        "standalone search wire tools must carry google_search: {tools:?}"
    );
    assert!(
        body.get("tool_config").is_none(),
        "standalone google_search search must not set tool_config: {body:?}"
    );
    assert_eq!(body["contents"][0]["parts"][0]["text"], "fixture query");
    // The standalone search must reuse the route output budget instead of a
    // hard-coded tiny cap that truncated the answer before the search ran.
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 1024);
}

fn gemini_grounded_search_response() -> Value {
    json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{ "text": "grounded answer" }]
            },
            "finishReason": "STOP",
            "groundingMetadata": {
                "webSearchQueries": ["fixture query"],
                "groundingChunks": [
                    { "web": { "uri": "https://example.test/first", "title": "First" } }
                ]
            }
        }],
        "usageMetadata": {
            "promptTokenCount": 4,
            "candidatesTokenCount": 6
        }
    })
}

fn gemini_unsearched_response(finish_reason: &str) -> Value {
    json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{ "text": "plain answer" }]
            },
            "finishReason": finish_reason
        }],
        "usageMetadata": {
            "promptTokenCount": 4,
            "candidatesTokenCount": 6
        }
    })
}

async fn run_gemini_native_search(
    response: Value,
    max_output_tokens: u32,
) -> (Value, ProviderNativeSearchOutcome) {
    let captured_body = Arc::new(Mutex::new(None::<Value>));
    let captured_body_for_server = captured_body.clone();
    let response_for_server = response;
    let base_url =
        spawn_test_server(Router::new().fallback(post(move |Json(body): Json<Value>| {
            let captured_body = captured_body_for_server.clone();
            let response = response_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(response)
            }
        })))
        .await;
    let mut fixture = ProviderFixture::gemini("gemini-key");
    fixture.config.base_url = base_url;
    fixture.config.builtin_web_search = Some(crate::config::ProviderBuiltinWebSearchConfig {
        enabled: true,
        kind: ProviderNativeWebSearchKind::Gemini,
        advertised_tool_type: "google_search".into(),
        backend_kind: "gemini_web_search".into(),
    });
    let provider = GeminiProvider::from_runtime_config(
        &fixture.config,
        "gemini-3-pro",
        max_output_tokens,
        fixture.home.path(),
        TEST_CLIENT_VERSION,
    )
    .unwrap();
    let outcome = provider
        .native_web_search(
            ProviderNativeWebSearchRequest {
                kind: ProviderNativeWebSearchKind::Gemini,
                provider_id: "gemini".into(),
                provider_model_ref: "gemini/gemini-3-pro".into(),
                advertised_tool_type: "google_search".into(),
                backend_kind: "gemini_web_search".into(),
                max_results: Some(5),
            },
            "fixture query",
        )
        .await
        .expect("standalone gemini native search must succeed");
    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture the request body");
    (body, outcome)
}

#[tokio::test]
async fn gemini_native_search_omits_output_budget_when_unset() {
    let (body, outcome) = run_gemini_native_search(gemini_grounded_search_response(), 0).await;
    let generation_config = body["generationConfig"]
        .as_object()
        .expect("search request must carry a generationConfig object");
    assert!(
        generation_config.get("maxOutputTokens").is_none(),
        "no configured budget must fall back to the upstream default: {body:?}"
    );
    assert!(outcome.search_executed);
    assert!(!outcome.output_budget_exhausted);
}

#[tokio::test]
async fn gemini_native_search_reports_output_budget_exhaustion() {
    let (_, outcome) =
        run_gemini_native_search(gemini_unsearched_response("MAX_TOKENS"), 1024).await;
    assert!(
        !outcome.search_executed,
        "a truncated answer is not search evidence"
    );
    assert!(
        outcome.output_budget_exhausted,
        "MAX_TOKENS without grounding must report the exhausted output budget"
    );
    assert!(outcome.citations.is_empty());
}

#[tokio::test]
async fn gemini_native_search_keeps_completed_non_search_distinct() {
    let (_, outcome) = run_gemini_native_search(gemini_unsearched_response("STOP"), 1024).await;
    assert!(!outcome.search_executed);
    assert!(
        !outcome.output_budget_exhausted,
        "a completed answer without grounding is not an output-budget problem"
    );
}
