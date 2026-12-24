//! Anthropic Messages API request/cache/context-management tests.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use super::support::*;
use super::*;
use crate::config::{
    AnthropicCacheStrategy, CredentialKind, CredentialSource, ProviderAuthConfig,
    ProviderEndpointId, ProviderId, ProviderRuntimeConfig, ProviderTransportKind,
};
use crate::provider::{
    http_trace::ProviderHttpTrace, provider_error_code, provider_transport_diagnostics,
};
use axum::{http::HeaderMap, routing::post, Json, Router};
use serde_json::{json, Value};
use std::path::Path;

#[tokio::test]
async fn anthropic_messages_auth_header_cases() {
    let captured_headers = Arc::new(Mutex::new(None::<HeaderMap>));
    let captured_headers_for_server = captured_headers.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |headers: HeaderMap| {
            let captured_headers = captured_headers_for_server.clone();
            async move {
                *captured_headers.lock().unwrap() = Some(headers);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    for (case, provider_id, route_provider, env_auth, credential, expected_authorization) in [
        // probe markers
        // An Anthropic-compatible endpoint without credentials stays anonymous.
        (
            "ollama_transport_stays_anonymous",
            "ollama",
            "ollama",
            false,
            None,
            None,
        ),
        // The built-in `magpie` provider binds an optional `MAGPIE_API_KEY`,
        // but loopback Magpie accepts anonymous requests: with the key unset
        // the transport sends no Authorization header instead of failing.
        (
            "magpie_default_endpoint_stays_anonymous",
            "magpie",
            "magpie",
            true,
            None,
            None,
        ),
        // Plan aliases materialize with `id = <provider>-<plan>` while
        // `route_provider` keeps `magpie`; the anonymous-access check follows
        // the route provider so an alias without a key still constructs.
        (
            "magpie_plan_alias_without_credential_stays_anonymous",
            "magpie-solo",
            "magpie",
            true,
            None,
            None,
        ),
        // An explicit credential is sent as a bearer token.
        (
            "magpie_explicit_env_credential_adds_authorization_header",
            "magpie",
            "magpie",
            true,
            Some("magpie-app-key"),
            Some("Bearer magpie-app-key"),
        ),
    ] {
        let provider_config = ProviderRuntimeConfig {
            timeouts: Default::default(),
            headers: Default::default(),
            id: ProviderId::parse(provider_id).unwrap(),
            route_provider: ProviderId::parse(route_provider).unwrap(),
            route_endpoint: ProviderEndpointId::default_endpoint(),
            transport: ProviderTransportKind::AnthropicMessages,
            base_url: base_url.clone(),
            auth: if env_auth {
                ProviderAuthConfig {
                    source: CredentialSource::Env,
                    kind: CredentialKind::ApiKey,
                    env: Some("MAGPIE_API_KEY".into()),
                    profile: None,
                    external: None,
                    client_id: None,
                }
            } else {
                Default::default()
            },
            credential: credential.map(str::to_string),
            credential_store_path: None,
            codex_home: None,
            originator: None,
            reasoning_effort: None,
            context_management: Default::default(),
            builtin_web_search: None,
        };
        let provider = AnthropicProvider::from_runtime_config(
            &provider_config,
            "magpie-default",
            1024,
            Path::new("."),
            true,
            TEST_CLIENT_VERSION,
        )
        .unwrap_or_else(|error| panic!("case={case}: provider should construct: {error}"));

        provider
            .complete_turn(ProviderTurnRequest::plain("hello", Vec::new(), Vec::new()))
            .await
            .unwrap_or_else(|error| panic!("case={case}: turn should complete: {error}"));

        // Reaching the `/v1/messages` route proves the root base URL resolves
        // to the Anthropic Messages path rather than `/v1/chat/completions`.
        {
            let headers = captured_headers.lock().unwrap();
            let headers = headers
                .as_ref()
                .unwrap_or_else(|| panic!("case={case}: server should capture headers"));
            assert_eq!(
                headers
                    .get("authorization")
                    .map(|value| value.to_str().unwrap()),
                expected_authorization,
                "case={case}"
            );
            assert_eq!(headers["anthropic-version"], "2023-06-01", "case={case}");
        }
        *captured_headers.lock().unwrap() = None;
    }
}

#[tokio::test]
async fn anthropic_request_lowers_prompt_frame_blocks_to_cache_control() {
    let captured_body = Arc::new(Mutex::new(None::<serde_json::Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<serde_json::Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    fixture.config.base_url = base_url;
    let provider = anthropic_provider(&fixture);

    let response = provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();

    // Assert that request_diagnostics.anthropic_cache is populated
    assert!(
        response.request_diagnostics.is_some(),
        "request_diagnostics should be populated"
    );
    let diagnostics = response.request_diagnostics.as_ref().unwrap();
    let timeline = diagnostics
        .transport_timeline
        .as_ref()
        .expect("Anthropic transport timeline");
    assert!(!timeline.streaming);
    assert!(timeline.request_started_at <= timeline.response_headers_at);
    let response_body_completed_at = timeline
        .response_body_completed_at
        .expect("Anthropic response body completion");
    assert!(timeline.response_headers_at <= response_body_completed_at);
    assert!(response_body_completed_at <= timeline.parse_completed_at);
    assert!(
        diagnostics.anthropic_cache.is_some(),
        "anthropic_cache diagnostics should be populated"
    );
    let cache_diagnostics = diagnostics.anthropic_cache.as_ref().unwrap();
    assert_eq!(cache_diagnostics.system_block_count, 2);
    assert!(!cache_diagnostics.cache_breakpoints.is_empty());
    let stable_prefix = diagnostics
        .stable_prefix
        .as_ref()
        .expect("stable prefix diagnostics");
    assert_eq!(stable_prefix.schema_version, 1);
    assert_eq!(stable_prefix.algorithm, "sha256");
    assert_eq!(stable_prefix.dynamic_tail_items, 0);
    let serialized = serde_json::to_string(stable_prefix).unwrap();
    assert!(!serialized.contains("stable system"));
    assert!(!serialized.contains("agent context"));

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    assert_eq!(body["system"][0]["text"], json!("stable system"));
    assert_eq!(
        body["system"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    // Non-TurnScoped context rides the system prefix instead of a
    // materialized conversation head.
    assert_eq!(body["system"][1]["text"], json!("agent context"));
    assert_eq!(
        body["system"][1]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    // The materialized context head is stripped and replaced by a
    // continuation placeholder carrying the rolling cache marker.
    assert_eq!(
        body["messages"][0]["content"][0]["text"],
        json!("Continue using the context above.")
    );
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
}

#[tokio::test]
async fn cache_strategies_skip_cache_mimicry_without_cache_control_capability() {
    for (case, strategy) in [
        (
            "claude_code_prompt_cache",
            AnthropicCacheStrategy::ClaudeCodePromptCache,
        ),
        ("messages_native", AnthropicCacheStrategy::MessagesNative),
    ] {
        let captured_body = Arc::new(Mutex::new(None::<serde_json::Value>));
        let captured_body_for_server = captured_body.clone();
        let base_url = spawn_test_server(Router::new().route(
            "/v1/messages",
            post(move |Json(body): Json<serde_json::Value>| {
                let captured_body = captured_body_for_server.clone();
                async move {
                    *captured_body.lock().unwrap() = Some(body);
                    Json(json!({
                        "content": [{ "type": "text", "text": "ok" }],
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 4, "output_tokens": 2 }
                    }))
                }
            }),
        ))
        .await;
        let mut fixture = ProviderFixture::anthropic("anthropic-token");
        {
            let provider_config = &mut fixture.config;
            provider_config.base_url = base_url;
            provider_config.context_management.cache_strategy = strategy;
            provider_config
                .context_management
                .cache_capabilities
                .cache_control = false;
        }
        let provider = anthropic_provider(&fixture);

        provider
            .complete_turn(provider_turn_request_with_prompt_frame())
            .await
            .unwrap();

        let body = captured_body
            .lock()
            .unwrap()
            .clone()
            .expect("server should capture request body");
        // Endpoints that ignore `cache_control` get no Claude-Code mimicry:
        // sampling stays caller-owned and no breakpoint/metadata fields ship.
        assert!(body.get("temperature").is_none(), "case={case}");
        assert!(body.get("metadata").is_none(), "case={case}");
        let system = body["system"].as_array().expect("system block array");
        assert_eq!(system.len(), 2, "case={case}");
        assert_eq!(system[0]["text"], json!("stable system"), "case={case}");
        assert_eq!(system[1]["text"], json!("agent context"), "case={case}");
        let serialized = serde_json::to_string(&body).unwrap();
        assert!(!serialized.contains("cache_control"));
        assert!(!serialized.contains("x-anthropic-billing-header"));
        // Context layout is preserved: the materialized context head is still
        // stripped and replaced by the continuation placeholder.
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            json!("Continue using the context above."),
            "case={case}"
        );
    }
}

#[tokio::test]
async fn anthropic_text_form_tool_call_protocol_failure_writes_failure_trace() {
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(|| async {
            Json(json!({
                "content": [{
                    "type": "text",
                    "text": "<tool_call><function=ExecCommand>{\"cmd\":\"echo ok\"}</function></tool_call>"
                }],
                "stop_reason": "tool_use",
                "usage": { "input_tokens": 4, "output_tokens": 2 }
            }))
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    fixture.config.base_url = base_url;
    let provider = anthropic_provider(&fixture).with_http_trace_for_tests(
        ProviderHttpTrace::failure_only_for_tests(fixture.home.path()),
    );
    let error = provider
        .complete_turn(ProviderTurnRequest::plain(
            "use a tool",
            Vec::new(),
            vec![ToolSpec {
                name: "ExecCommand".into(),
                description: "Run a command".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "cmd": { "type": "string" }
                    },
                    "required": ["cmd"]
                }),
                freeform_grammar: None,
            }],
        ))
        .await
        .expect_err("text-form tool calls with stop_reason=tool_use should fail");

    let diagnostics =
        provider_transport_diagnostics(&error).expect("error should include diagnostics");
    assert_eq!(diagnostics.stage, "response_protocol");
    assert_eq!(diagnostics.provider.as_deref(), Some("anthropic"));
    let trace = diagnostics
        .http_trace
        .as_ref()
        .expect("failure trace should be written");
    assert_eq!(trace.mode, "failure_only");
    assert!(Path::new(&trace.path).exists());
    let trace_text = std::fs::read_to_string(&trace.path).unwrap();
    assert!(trace_text.contains("\"type\":\"request\""));
    assert!(trace_text.contains("\"type\":\"response_body\""));
    assert!(trace_text.contains("\"name\":\"ExecCommand\""));
    assert!(!trace_text.contains("anthropic-token"));
}

#[tokio::test]
async fn anthropic_zero_block_tool_use_stop_fails_as_retryable_protocol_violation() {
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(|| async {
            Json(json!({
                "content": [{ "type": "text", "text": "I will check the repository." }],
                "stop_reason": "tool_use",
                "usage": { "input_tokens": 4, "output_tokens": 2 }
            }))
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    fixture.config.base_url = base_url;
    let provider = anthropic_provider(&fixture);
    let error = provider
        .complete_turn(ProviderTurnRequest::plain(
            "use a tool",
            Vec::new(),
            vec![ToolSpec {
                name: "ExecCommand".into(),
                description: "Run a command".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "cmd": { "type": "string" }
                    },
                    "required": ["cmd"]
                }),
                freeform_grammar: None,
            }],
        ))
        .await
        .expect_err("zero-block tool_use stop_reason should fail");

    let diagnostics =
        provider_transport_diagnostics(&error).expect("error should include diagnostics");
    assert_eq!(diagnostics.stage, "response_protocol");
    assert_eq!(diagnostics.provider.as_deref(), Some("anthropic"));
    let transport_error = error
        .downcast_ref::<crate::provider::retry::ProviderTransportError>()
        .expect("error should be a provider transport error");
    assert!(matches!(
        transport_error.classification.kind,
        crate::provider::retry::ProviderFailureKind::InvalidResponse
    ));
    assert!(matches!(
        transport_error.classification.disposition,
        crate::provider::retry::RetryDisposition::Retryable
    ));
}

#[tokio::test]
async fn anthropic_continuation_request_retains_cache_control_prompt_anchors() {
    let captured_body = Arc::new(Mutex::new(None::<serde_json::Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<serde_json::Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": {
                        "input_tokens": 4,
                        "output_tokens": 2,
                        "cache_read_input_tokens": 20
                    }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    fixture.config.base_url = base_url;
    let provider = anthropic_provider(&fixture);

    let response = provider
        .complete_turn(provider_continuation_request_with_prompt_frame())
        .await
        .unwrap();

    // Assert that request_diagnostics.anthropic_cache is populated for continuations
    assert!(
        response.request_diagnostics.is_some(),
        "request_diagnostics should be populated for continuations"
    );
    let diagnostics = response.request_diagnostics.as_ref().unwrap();
    assert!(
        diagnostics.anthropic_cache.is_some(),
        "anthropic_cache diagnostics should be populated for continuations"
    );
    let cache_diagnostics = diagnostics.anthropic_cache.as_ref().unwrap();
    assert_eq!(cache_diagnostics.system_block_count, 2); // Structured system + context prefix
    assert_eq!(cache_diagnostics.tools_count, 0); // No tools in continuation request

    assert_eq!(
        response
            .cache_usage
            .as_ref()
            .map(|usage| usage.read_input_tokens),
        Some(20)
    );
    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    assert_eq!(
        body["system"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(body["system"][1]["text"], json!("agent context"));
    assert_eq!(
        body["system"][1]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    // The stripped context head leaves a placeholder user turn that carries
    // no cache anchor; the rolling marker stays on the latest tool result.
    assert_eq!(
        body["messages"][0]["content"][0]["text"],
        json!("Continue using the context above.")
    );
    assert_eq!(body["messages"][0]["content"][0].get("cache_control"), None);
    assert_eq!(body["messages"][1]["content"][0]["type"], json!("tool_use"));
    assert_eq!(
        body["messages"][2]["content"][0]["type"],
        json!("tool_result")
    );
    assert_eq!(
        body["messages"][2]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert!(cache_diagnostics
        .cache_breakpoints
        .iter()
        .any(|breakpoint| {
            breakpoint.location == "messages[2].content[0]"
                && breakpoint.stability == "conversation_tail"
        }));
}

#[tokio::test]
async fn anthropic_claude_code_prompt_cache_strategy_preserves_structured_system_blocks() {
    let captured_body = Arc::new(Mutex::new(None::<serde_json::Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<serde_json::Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    let anthropic = &mut fixture.config;
    anthropic.base_url = base_url;
    anthropic.context_management.cache_strategy = AnthropicCacheStrategy::ClaudeCodePromptCache;
    anthropic.context_management.betas = vec![
        "claude-code-20250219".into(),
        "prompt-caching-scope-2026-01-05".into(),
    ];
    let provider = anthropic_provider(&fixture);

    let mut request = provider_turn_request_with_prompt_frame();
    request
        .prompt_frame
        .cache
        .as_mut()
        .unwrap()
        .prompt_cache_key = "cache\"key\\with\nnewline".into();
    request
        .conversation
        .push(ConversationMessage::UserText("implement it".into()));
    let response = provider.complete_turn(request).await.unwrap();

    let diagnostics = response.request_diagnostics.as_ref().unwrap();
    assert_eq!(
        diagnostics.request_lowering_mode,
        "claude_code_prompt_cache"
    );
    let cache_diagnostics = diagnostics.anthropic_cache.as_ref().unwrap();
    assert_eq!(cache_diagnostics.cache_strategy, "claude_code_prompt_cache");
    assert_eq!(cache_diagnostics.system_cache_control_count, 2);
    assert_eq!(cache_diagnostics.message_cache_control_count, 1);
    assert_eq!(cache_diagnostics.conversation_message_count, 1);

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    assert_eq!(
        body["betas"],
        json!(["claude-code-20250219", "prompt-caching-scope-2026-01-05"])
    );
    assert_eq!(body["temperature"], json!(1.0));
    let user_id: serde_json::Value = serde_json::from_str(
        body["metadata"]["user_id"]
            .as_str()
            .expect("metadata user_id should be a string"),
    )
    .expect("metadata user_id should contain valid escaped JSON");
    let session_id = user_id["session_id"]
        .as_str()
        .expect("metadata session_id should be a string");
    assert_ne!(session_id, "cache\"key\\with\nnewline");
    assert!(session_id.len() >= 6 && session_id.len() <= 64);
    assert!(session_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
    assert!(session_id.starts_with("cache-key-with-newline-"));
    assert_eq!(
        body["system"][0]["text"],
        json!("x-anthropic-billing-header: holon")
    );
    assert!(body["system"][0].get("cache_control").is_none());
    assert_eq!(body["system"][1]["text"], json!("stable system"));
    assert_eq!(
        body["system"][1]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(body["system"][2]["text"], json!("agent context"));
    assert_eq!(
        body["system"][2]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        body["messages"][0]["content"][0]["text"],
        json!("implement it")
    );
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
}

#[tokio::test]
async fn anthropic_request_emits_context_management_when_enabled() {
    let captured_body = Arc::new(Mutex::new(None::<serde_json::Value>));
    let captured_beta = Arc::new(Mutex::new(None::<String>));
    let captured_body_for_server = captured_body.clone();
    let captured_beta_for_server = captured_beta.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(
            move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                let captured_body = captured_body_for_server.clone();
                let captured_beta = captured_beta_for_server.clone();
                async move {
                    *captured_body.lock().unwrap() = Some(body);
                    *captured_beta.lock().unwrap() = headers
                        .get("anthropic-beta")
                        .and_then(|value| value.to_str().ok())
                        .map(ToString::to_string);
                    Json(json!({
                        "content": [{ "type": "text", "text": "ok" }],
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 4, "output_tokens": 2 }
                    }))
                }
            },
        ),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    fixture.config.base_url = base_url;
    fixture.config.context_management.enabled = true;
    fixture.config.context_management.trigger_input_tokens = 12_000;
    fixture.config.context_management.keep_recent_tool_uses = 4;
    fixture
        .config
        .context_management
        .clear_at_least_input_tokens = Some(2_000);
    let provider = anthropic_provider(&fixture);

    provider
        .complete_turn(provider_continuation_request_with_prompt_frame())
        .await
        .unwrap();

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    assert_eq!(
        captured_beta.lock().unwrap().as_deref(),
        Some("context-management-2025-06-27")
    );
    assert_eq!(
        body["context_management"]["edits"][0],
        json!({
            "type": "clear_tool_uses_20250919",
            "trigger": { "type": "input_tokens", "value": 12000 },
            "keep": { "type": "tool_uses", "value": 4 },
            "exclude_tools": ["ApplyPatch"],
            "clear_at_least": { "type": "input_tokens", "value": 2000 }
        })
    );
    assert!(provider
        .prompt_capabilities()
        .contains(&ProviderPromptCapability::ContextManagement));
}

#[tokio::test]
async fn anthropic_response_preserves_thinking_blocks_for_round_trip() {
    for (case, thinking_block, expected_wire) in [
        (
            "thinking",
            ModelBlock::Thinking {
                text: "I need to inspect the repository.".into(),
                signature: "opaque-signature".into(),
            },
            json!({ "type": "thinking", "thinking": "I need to inspect the repository.", "signature": "opaque-signature" }),
        ),
        (
            "redacted_thinking",
            ModelBlock::RedactedThinking {
                data: "opaque-redacted-data".into(),
            },
            json!({ "type": "redacted_thinking", "data": "opaque-redacted-data" }),
        ),
    ] {
        let captured_body = Arc::new(Mutex::new(None::<Value>));
        let captured_body_for_server = captured_body.clone();
        let base_url = spawn_test_server(Router::new().route(
            "/v1/messages",
            post(move |Json(body): Json<Value>| {
                let captured_body = captured_body_for_server.clone();
                async move {
                    *captured_body.lock().unwrap() = Some(body);
                    Json(json!({
                        "content": [{ "type": "text", "text": "ok" }],
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 4, "output_tokens": 2 }
                    }))
                }
            }),
        ))
        .await;
        let mut fixture = ProviderFixture::anthropic("anthropic-token");
        let anthropic = &mut fixture.config;
        anthropic.base_url = base_url;
        anthropic.context_management.cache_strategy = AnthropicCacheStrategy::MessagesNative;
        let provider = anthropic_provider(&fixture);

        let mut request = provider_turn_request_with_prompt_frame();
        request.conversation.extend([
            ConversationMessage::AssistantBlocks(vec![
                thinking_block,
                ModelBlock::ToolUse {
                    id: "tool-1".into(),
                    name: "ProbeTool".into(),
                    input: json!({ "reason": "round-trip" }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ]),
            ConversationMessage::UserToolResults(vec![ToolResultBlock {
                tool_use_id: "tool-1".into(),
                content: "probe_result=OK".into(),
                is_error: false,
                error: None,
            }]),
        ]);

        provider.complete_turn(request).await.unwrap();

        let body = captured_body
            .lock()
            .unwrap()
            .clone()
            .expect("server should capture request body");
        let assistant_content = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(assistant_content[0], expected_wire, "case={case}");
        assert_eq!(
            assistant_content[1]["type"],
            json!("tool_use"),
            "case={case}"
        );
    }
}

#[tokio::test]
async fn anthropic_response_parses_thinking_and_redacted_thinking_blocks() {
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(_body): Json<Value>| async move {
            Json(json!({
                "content": [
                    {
                        "type": "thinking",
                        "thinking": "I should use the tool.",
                        "signature": "opaque-signature"
                    },
                    {
                        "type": "redacted_thinking",
                        "data": "opaque-redacted-data"
                    },
                    {
                        "type": "tool_use",
                        "id": "tool-1",
                        "name": "ProbeTool",
                        "input": { "reason": "parse" }
                    }
                ],
                "stop_reason": "tool_use",
                "usage": { "input_tokens": 4, "output_tokens": 2 }
            }))
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    let anthropic = &mut fixture.config;
    anthropic.base_url = base_url;
    anthropic.context_management.cache_strategy = AnthropicCacheStrategy::MessagesNative;
    let provider = anthropic_provider(&fixture);

    let response = provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();

    assert!(matches!(
        &response.blocks[0],
        ModelBlock::Thinking { text, signature }
            if text == "I should use the tool." && signature == "opaque-signature"
    ));
    assert!(matches!(
        &response.blocks[1],
        ModelBlock::RedactedThinking { data } if data == "opaque-redacted-data"
    ));
    assert!(matches!(
        &response.blocks[2],
        ModelBlock::ToolUse { id, name, .. } if id == "tool-1" && name == "ProbeTool"
    ));
}

#[tokio::test]
async fn anthropic_claude_code_prompt_cache_strategy_uses_valid_default_session_id() {
    let captured_body = Arc::new(Mutex::new(None::<Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    let anthropic = &mut fixture.config;
    anthropic.base_url = base_url;
    anthropic.context_management.cache_strategy = AnthropicCacheStrategy::ClaudeCodePromptCache;
    let provider = anthropic_provider(&fixture);

    provider
        .complete_turn(provider_turn_request())
        .await
        .unwrap();

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    let user_id: Value = serde_json::from_str(
        body["metadata"]["user_id"]
            .as_str()
            .expect("metadata user_id should be a string"),
    )
    .expect("metadata user_id should contain valid escaped JSON");
    assert_eq!(user_id["session_id"], json!("holon-default"));
}

#[tokio::test]
async fn anthropic_claude_code_prompt_cache_strategy_keeps_non_empty_initial_messages() {
    let captured_body = Arc::new(Mutex::new(None::<Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    let anthropic = &mut fixture.config;
    anthropic.base_url = base_url;
    anthropic.context_management.cache_strategy = AnthropicCacheStrategy::ClaudeCodePromptCache;
    let provider = anthropic_provider(&fixture);

    provider
        .complete_turn(provider_turn_request_with_prompt_frame())
        .await
        .unwrap();

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    let messages = body["messages"]
        .as_array()
        .expect("messages should be an array");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], json!("user"));
    assert_eq!(
        messages[0]["content"][0]["text"],
        json!("Continue using the context above.")
    );
    assert_ne!(messages[0]["content"][0]["text"], body["system"][2]["text"]);
}

#[tokio::test]
async fn anthropic_claude_code_prompt_cache_strategy_marks_tool_results() {
    let captured_body = Arc::new(Mutex::new(None::<Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    let anthropic = &mut fixture.config;
    anthropic.base_url = base_url;
    anthropic.context_management.cache_strategy = AnthropicCacheStrategy::ClaudeCodePromptCache;
    let provider = anthropic_provider(&fixture);

    let mut request = provider_turn_request_with_prompt_frame();
    request.conversation.extend([
        ConversationMessage::AssistantBlocks(vec![
            ModelBlock::Text {
                text: "I'll inspect the issue first.".into(),
            },
            ModelBlock::ToolUse {
                id: "exec-1".into(),
                name: "ExecCommand".into(),
                input: json!({ "cmd": "gh issue view 565" }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            },
        ]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "exec-1".into(),
            content: "Process exited with code 0\n\nstdout:\n{}".into(),
            is_error: false,
            error: None,
        }]),
    ]);

    let response = provider.complete_turn(request).await.unwrap();

    let cache_diagnostics = response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.anthropic_cache.as_ref())
        .expect("anthropic cache diagnostics should be present");
    assert_eq!(cache_diagnostics.conversation_message_count, 3);
    assert_eq!(cache_diagnostics.message_cache_control_count, 1);

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    assert_eq!(body["messages"].as_array().unwrap().len(), 3);
    assert_eq!(body["messages"][0]["role"], json!("user"));
    assert_eq!(
        body["messages"][0]["content"][0]["text"],
        json!("Continue using the context above.")
    );
    assert!(body["messages"][1]["content"][0]
        .get("cache_control")
        .is_none());
    assert!(body["messages"][1]["content"][1]
        .get("cache_control")
        .is_none());
    assert_eq!(
        body["messages"][2]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(body["messages"][1]["content"][1]["type"], json!("tool_use"));
    assert_eq!(
        body["messages"][2]["content"][0]["type"],
        json!("tool_result")
    );
}

#[tokio::test]
async fn ollama_tool_result_tail_appends_placeholder_user_text() {
    for (case, include_earlier_user_text) in [
        ("tool_only_round", false),
        ("tool_result_tail_with_history", true),
    ] {
        assert_ollama_tool_result_tail_has_placeholder(include_earlier_user_text, case).await;
    }
}

async fn assert_ollama_tool_result_tail_has_placeholder(
    include_earlier_user_text: bool,
    case: &str,
) {
    let captured_body = Arc::new(Mutex::new(None::<serde_json::Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<serde_json::Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let provider_config = ProviderRuntimeConfig {
        timeouts: Default::default(),
        headers: Default::default(),
        id: ProviderId::parse("ollama").unwrap(),
        route_provider: ProviderId::parse("ollama").unwrap(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::AnthropicMessages,
        base_url,
        auth: Default::default(),
        credential: None,
        credential_store_path: None,
        codex_home: None,
        originator: None,
        reasoning_effort: None,
        context_management: Default::default(),
        builtin_web_search: None,
    };
    let provider = AnthropicProvider::from_runtime_config(
        &provider_config,
        "qwen3.8:latest",
        1024,
        Path::new("."),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let mut conversation = vec![
        ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
            id: "exec-1".into(),
            name: "ExecCommand".into(),
            input: json!({ "cmd": "ls /tmp" }),
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        }]),
        ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: "exec-1".into(),
            content: "stdout:\na.txt\nb.txt".into(),
            is_error: false,
            error: None,
        }]),
    ];
    if include_earlier_user_text {
        conversation.insert(0, ConversationMessage::UserText("original query".into()));
    }
    let request = ProviderTurnRequest::plain("system", conversation, Vec::new());
    provider.complete_turn(request).await.unwrap();

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    let messages = body["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    assert_eq!(last["role"], json!("user"), "case={case}");
    let blocks = last["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2, "case={case}");
    assert_eq!(blocks[0]["type"], json!("tool_result"), "case={case}");
    assert_eq!(blocks[0]["tool_use_id"], json!("exec-1"), "case={case}");
    assert_eq!(
        blocks[0]["content"],
        json!("stdout:\na.txt\nb.txt"),
        "case={case}"
    );
    let placeholder = blocks.last().unwrap();
    assert_eq!(placeholder["type"], json!("text"), "case={case}");
    assert_eq!(placeholder["text"], json!("(continue)"), "case={case}");
    if include_earlier_user_text {
        assert_eq!(
            messages[0]["content"][0]["text"],
            json!("original query"),
            "case={case}"
        );
    }
}

#[tokio::test]
async fn anthropic_tool_only_round_does_not_append_placeholder_user_text() {
    let captured_body = Arc::new(Mutex::new(None::<serde_json::Value>));
    let captured_body_for_server = captured_body.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<serde_json::Value>| {
            let captured_body = captured_body_for_server.clone();
            async move {
                *captured_body.lock().unwrap() = Some(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    fixture.config.base_url = base_url;
    let provider = anthropic_provider(&fixture);

    let request = ProviderTurnRequest::plain(
        "system",
        vec![
            ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
                id: "exec-1".into(),
                name: "ExecCommand".into(),
                input: json!({ "cmd": "ls /tmp" }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }]),
            ConversationMessage::UserToolResults(vec![ToolResultBlock {
                tool_use_id: "exec-1".into(),
                content: "stdout:\na.txt\nb.txt".into(),
                is_error: false,
                error: None,
            }]),
        ],
        Vec::new(),
    );
    provider.complete_turn(request).await.unwrap();

    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("server should capture request body");
    let messages = body["messages"].as_array().unwrap();
    for message in messages {
        if message["role"] == json!("user") {
            for block in message["content"].as_array().unwrap() {
                assert_ne!(block["type"], json!("text"));
            }
        }
    }
}

#[tokio::test]
async fn anthropic_context_budget_overflow_fails_before_http_send() {
    let request_count = Arc::new(AtomicUsize::new(0));
    let request_count_for_server = request_count.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let request_count = request_count_for_server.clone();
            async move {
                request_count.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "content": [{ "type": "text", "text": "unexpected request" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    fixture.config.base_url = format!("{base_url}?api_key=query-secret");
    let provider_config = &fixture.config;
    let provider = AnthropicProvider::from_runtime_config_with_context_window(
        provider_config,
        "qwen3.8:latest",
        8192,
        Some(8192),
        fixture.home.path(),
        false,
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let error = provider
        .complete_turn(ProviderTurnRequest::plain(
            &"x".repeat(40_000),
            vec![ConversationMessage::UserText("continue".into())],
            vec![ToolSpec {
                name: "ExecCommand".into(),
                description: "Run a command with a large tool schema".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "cmd": { "type": "string" }
                    },
                    "required": ["cmd"]
                }),
                freeform_grammar: None,
            }],
        ))
        .await
        .expect_err("an oversized final payload should fail before sending");

    assert_eq!(request_count.load(Ordering::SeqCst), 0);
    assert_eq!(provider_error_code(&error), Some("context_length_exceeded"));
    let diagnostics =
        provider_transport_diagnostics(&error).expect("overflow should include diagnostics");
    assert_eq!(diagnostics.stage, "request_preflight");
    assert!(diagnostics
        .url
        .as_deref()
        .is_some_and(|url| { !url.contains("query-secret") && !url.contains("api_key") }));
    let budget = diagnostics
        .context_budget
        .as_ref()
        .expect("overflow should include context budget diagnostics");
    assert!(budget.estimated_input_tokens > 8_000);
    assert_eq!(budget.estimated_text_tokens, budget.estimated_input_tokens);
    assert_eq!(budget.image_reserve_tokens, 0);
    assert_eq!(budget.image_count, 0);
    assert_eq!(budget.inline_image_base64_bytes, 0);
    assert_eq!(budget.estimated_inline_image_decoded_bytes, 0);
    assert_eq!(budget.requested_output_tokens, 1);
    assert_eq!(budget.context_window_tokens, 8_192);
    assert!(budget.overflow_tokens > 0);
    assert!(budget
        .suggestion
        .contains("increase the provider context window"));
    let serialized = serde_json::to_string(diagnostics).unwrap();
    assert!(!serialized.contains("anthropic-token"));
    assert!(!serialized.contains("query-secret"));
}

async fn history_image_preflight(
    optional_history: bool,
    context_window_tokens: usize,
    context: &str,
    cache_strategy: Option<AnthropicCacheStrategy>,
) -> (anyhow::Result<ProviderTurnResponse>, Vec<Value>) {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let captured = bodies.clone();
    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                captured.lock().unwrap().push(body);
                Json(json!({
                    "content": [{ "type": "text", "text": "ok" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 4, "output_tokens": 2 }
                }))
            }
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("anthropic-token");
    let config = &mut fixture.config;
    config.base_url = base_url;
    if let Some(strategy) = cache_strategy {
        config.context_management.cache_strategy = strategy;
        config.context_management.cache_capabilities.cache_control = true;
    }
    let provider = AnthropicProvider::from_runtime_config_with_context_window(
        config,
        "qwen3.8:latest",
        8192,
        // Admission pressure comes from image reserves/context, not base64 length.
        Some(context_window_tokens),
        fixture.home.path(),
        false,
        TEST_CLIENT_VERSION,
    )
    .unwrap();
    let mut request = ProviderTurnRequest::plain(
        "Inspect the current image; use prior observations when relevant.",
        vec![
            ConversationMessage::UserText(context.into()),
            ConversationMessage::UserImage {
                prompt: "historical image".into(),
                media_type: "image/png".into(),
                data_base64: "A".repeat(40_000).into(),
                optional_history,
            },
            ConversationMessage::UserImage {
                prompt: "current image".into(),
                media_type: "image/png".into(),
                data_base64: String::from("Y3VycmVudA==").into(),
                optional_history: false,
            },
        ],
        Vec::new(),
    );
    request
        .conversation
        .push(ConversationMessage::UserBlocks(vec![PromptContentBlock {
            text: "current_time: 2026-10-21T04:30:00+00:00\ntimezone: UTC".into(),
            stability: PromptStability::TurnScoped,
            cache_breakpoint: false,
        }]));
    let result = provider.complete_turn(request).await;
    let captured = bodies.lock().unwrap().clone();
    (result, captured)
}

#[tokio::test]
async fn anthropic_optional_history_image_overflow_preserves_observation_and_current_image() {
    let context = "Reference: ![prior](workspace://ws_test/prior.png)\n\
        ViewImage observation: the prior chart has three blue bars.";
    let (result, bodies) = history_image_preflight(true, 6_144, context, None).await;
    result.expect("optional historical images should not cause a context rejection");
    assert_eq!(bodies.len(), 1, "only the checked, reduced request is sent");
    let messages = bodies[0]["messages"].to_string();
    assert!(messages.contains(context.split('\n').next().unwrap()));
    assert!(messages.contains("the prior chart has three blue bars"));
    assert!(messages.contains("Historical original images were omitted"));
    assert!(messages.contains("current image"));
    assert!(messages.contains("Y3VycmVudA=="));
    assert!(!messages.contains(&"A".repeat(100)));
    assert_eq!(messages.matches("\"type\":\"image\"").count(), 1);
    assert!(
        bodies[0]["max_tokens"].as_u64().unwrap() > 1,
        "output allowance must also be recomputed after omitting history images"
    );

    // case=without_observation: an omitted image without a prior observation
    // must not fabricate one.
    let (result, bodies) =
        history_image_preflight(true, 6_144, "Only an old reference.", None).await;
    result.unwrap();
    let messages = bodies[0]["messages"].to_string();
    assert!(messages.contains("Only an old reference."));
    assert!(messages.contains("if present in this context"));
}

#[tokio::test]
async fn anthropic_required_image_overflow_still_fails_before_http_send() {
    let (result, bodies) =
        history_image_preflight(false, 6_144, "Inspect both images.", None).await;
    let error = result.expect_err("required images must not be silently omitted");
    assert_eq!(provider_error_code(&error), Some("context_length_exceeded"));
    assert!(bodies.is_empty());
    let diagnostics = provider_transport_diagnostics(&error).unwrap();
    let budget = diagnostics.context_budget.as_ref().unwrap();
    assert_eq!(budget.image_count, 2);
    assert_eq!(budget.image_reserve_tokens, 3_136);
    assert_eq!(budget.inline_image_base64_bytes, 40_012);
    assert_eq!(budget.estimated_inline_image_decoded_bytes, 30_007);
    assert_eq!(
        budget.estimated_input_tokens,
        budget.estimated_text_tokens + budget.image_reserve_tokens
    );
    let serialized = serde_json::to_string(diagnostics).unwrap();
    assert!(!serialized.contains(&"A".repeat(100)));
    assert!(!serialized.contains("Y3VycmVudA=="));
    assert!(!serialized.contains("Inspect both images."));
}

#[tokio::test]
async fn anthropic_optional_history_image_omission_rechecks_text_budget() {
    let (result, bodies) = history_image_preflight(true, 12_288, &"text ".repeat(8000), None).await;
    let error = result.expect_err("removing images must not bypass the text budget");
    assert_eq!(provider_error_code(&error), Some("context_length_exceeded"));
    assert!(bodies.is_empty());
    let diagnostics = provider_transport_diagnostics(&error).unwrap();
    let budget = diagnostics.context_budget.as_ref().unwrap();
    assert!(
        budget.estimated_text_tokens + budget.safety_headroom_tokens > budget.context_window_tokens,
        "text must still exceed the window after optional images are omitted"
    );
    assert_eq!(
        budget.image_count, 1,
        "diagnostics describe the final payload"
    );
    assert_eq!(budget.image_reserve_tokens, 1_568);
    assert_eq!(budget.inline_image_base64_bytes, 12);
    assert_eq!(budget.estimated_inline_image_decoded_bytes, 7);
}

#[tokio::test]
async fn anthropic_optional_history_image_under_budget_is_unchanged() {
    let (result, bodies) = history_image_preflight(true, 32_768, "Original reference.", None).await;
    result.unwrap();
    assert_eq!(bodies.len(), 1);
    let messages = bodies[0]["messages"].to_string();
    assert_eq!(messages.matches("\"type\":\"image\"").count(), 2);
    assert!(!messages.contains("Historical original images were omitted"));
}

#[tokio::test]
async fn anthropic_optional_history_image_omission_preserves_time_cache_boundary() {
    for strategy in [
        AnthropicCacheStrategy::MessagesNative,
        AnthropicCacheStrategy::ClaudeCodePromptCache,
    ] {
        let (result, bodies) =
            history_image_preflight(true, 6_144, "Prior reference.", Some(strategy)).await;
        result.unwrap();
        assert_eq!(bodies.len(), 1);
        let blocks: Vec<_> = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .collect();
        let time_index = blocks
            .iter()
            .position(|block| {
                block["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("current_time:"))
            })
            .unwrap();
        let marker_index = blocks
            .iter()
            .rposition(|block| block.get("cache_control").is_some())
            .expect("cache-enabled request should mark history");
        assert!(
            marker_index < time_index,
            "{strategy:?}: time must not be cached"
        );
        assert_eq!(time_index, blocks.len() - 1, "time remains the final block");
        assert!(!bodies[0]["system"].to_string().contains("current_time"));
    }
}

#[test]
fn anthropic_preview_context_retry_compares_full_wire_payload_excluding_max_tokens() {
    let fixture = ProviderFixture::anthropic("test-key");
    let provider = AnthropicProvider::from_runtime_config_with_context_window(
        &fixture.config,
        "claude-sonnet-4-6",
        4_096,
        Some(16_384),
        fixture.home.path(),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();
    let provider_large_max_tokens = AnthropicProvider::from_runtime_config_with_context_window(
        &fixture.config,
        "claude-sonnet-4-6",
        8_192,
        Some(16_384),
        fixture.home.path(),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();
    let provider_without_window = AnthropicProvider::from_runtime_config_with_context_window(
        &fixture.config,
        "claude-sonnet-4-6",
        4_096,
        None,
        fixture.home.path(),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let mut previous = provider_turn_request();
    previous
        .conversation
        .push(ConversationMessage::UserText("context ".repeat(2_000)));
    let candidate = provider_turn_request();

    assert!(provider_without_window
        .preview_context_retry(&previous, &candidate)
        .is_none());

    let preview = provider
        .preview_context_retry(&previous, &candidate)
        .expect("AnthropicProvider with context_window_tokens must preview context retries");
    assert!(preview.smaller);
    assert!(preview.fits);
    assert!(preview.candidate_input_tokens < preview.previous_input_tokens);
    assert_eq!(preview.requested_output_tokens, 4_096);
    assert!(preview.effective_output_tokens > 0);

    // Changing max_tokens must not change the estimated input tokens ("max_tokens" is excluded).
    let preview_large = provider_large_max_tokens
        .preview_context_retry(&previous, &candidate)
        .expect("preview should succeed with larger max_tokens");
    assert_eq!(
        preview.previous_input_tokens,
        preview_large.previous_input_tokens
    );
    assert_eq!(
        preview.candidate_input_tokens,
        preview_large.candidate_input_tokens
    );

    let unchanged = provider
        .preview_context_retry(&candidate, &candidate)
        .expect("unchanged preview should still evaluate");
    assert!(!unchanged.smaller);
}

#[tokio::test]
async fn anthropic_pre_stream_http_400_and_mid_stream_error_record_response_stream_started() {
    use crate::provider::provider_error_is_http_context_length_exceeded;
    use axum::http::StatusCode;

    let base_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 150000 tokens > 128000 maximum"}}"#,
            )
        }),
    ))
    .await;
    let mut fixture = ProviderFixture::anthropic("test-key");
    fixture.config.base_url = base_url;
    let provider = AnthropicProvider::from_runtime_config_with_context_window(
        &fixture.config,
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        fixture.home.path(),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();

    let err = provider
        .complete_turn(provider_turn_request())
        .await
        .expect_err("HTTP 400 overflow must fail");
    assert!(provider_error_is_http_context_length_exceeded(&err));
    let diag = provider_transport_diagnostics(&err).expect("HTTP 400 must attach diagnostics");
    assert_eq!(diag.status, Some(400));
    assert_eq!(diag.streaming, Some(true));
    assert_eq!(diag.response_stream_started, Some(false));

    // HTTP 200 SSE that emits an error event after stream starts must mark response_stream_started=true.
    let sse_error_body = chunked_http_response(&[
        b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"content\":[]}}\n\n",
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"stream interrupted\"}}\n\n",
    ]);
    let stream_url = spawn_raw_http_server_bytes_sequence(vec![sse_error_body]).await;
    let mut stream_fixture = ProviderFixture::anthropic("test-key");
    stream_fixture.config.base_url = stream_url;
    let stream_provider = AnthropicProvider::from_runtime_config_with_context_window(
        &stream_fixture.config,
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        stream_fixture.home.path(),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();
    let stream_err = stream_provider
        .complete_turn(provider_turn_request())
        .await
        .expect_err("SSE error event must fail");
    assert!(!provider_error_is_http_context_length_exceeded(&stream_err));
    let stream_diag =
        provider_transport_diagnostics(&stream_err).expect("SSE error must attach diagnostics");
    assert_eq!(stream_diag.response_stream_started, Some(true));

    // Pre-stream HTTP 413 with explicit input overflow also records response_stream_started=false.
    let http_413_url = spawn_test_server(Router::new().route(
        "/v1/messages",
        post(|| async {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#,
            )
        }),
    ))
    .await;
    let mut fixture_413 = ProviderFixture::anthropic("test-key");
    fixture_413.config.base_url = http_413_url;
    let provider_413 = AnthropicProvider::from_runtime_config_with_context_window(
        &fixture_413.config,
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        fixture_413.home.path(),
        true,
        TEST_CLIENT_VERSION,
    )
    .unwrap();
    let err_413 = provider_413
        .complete_turn(provider_turn_request())
        .await
        .expect_err("HTTP 413 overflow must fail");
    assert!(provider_error_is_http_context_length_exceeded(&err_413));
    let diag_413 = provider_transport_diagnostics(&err_413).expect("HTTP 413 diagnostics");
    assert_eq!(diag_413.status, Some(413));
    assert_eq!(diag_413.streaming, Some(true));
    assert_eq!(diag_413.response_stream_started, Some(false));
}
