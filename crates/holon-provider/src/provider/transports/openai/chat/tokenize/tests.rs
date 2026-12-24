use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::Redirect;
use axum::{routing::post, Json, Router};
use holon_domain::ToolSpec;
use serde_json::{json, Value};

use super::{is_llamacpp_token_count_eligible, llamacpp_root_url, LlamaCppTokenCounter};
use crate::config::{
    CredentialKind, CredentialSource, ProviderAuthConfig, ProviderEndpointId, ProviderId,
    ProviderRuntimeConfig, ProviderTransportKind,
};
use crate::provider::transports::OpenAiChatCompletionsProvider;
use crate::provider::{
    AgentProvider, ConversationMessage, ModelBlock, ModelToolCallKind,
    ProviderInputTokenCountSource, ProviderPromptFrame, ProviderTurnRequest, ToolResultBlock,
};

fn test_chat_provider_config(provider: &str, base_url: &str) -> ProviderRuntimeConfig {
    let provider_id = ProviderId::parse(provider).unwrap();
    ProviderRuntimeConfig {
        id: provider_id.clone(),
        route_provider: provider_id,
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::OpenAiChatCompletions,
        base_url: base_url.to_string(),
        auth: ProviderAuthConfig {
            source: CredentialSource::None,
            kind: CredentialKind::None,
            env: None,
            profile: None,
            external: None,
            client_id: None,
        },
        credential: None,
        credential_store_path: None,
        codex_home: None,
        originator: None,
        headers: Default::default(),
        timeouts: Default::default(),
        reasoning_effort: None,
        builtin_web_search: None,
        context_management: Default::default(),
    }
}

fn synthetic_multiturn_request() -> ProviderTurnRequest {
    let tools = vec![ToolSpec {
        name: "ExecCommand".into(),
        description: "Execute a workspace command and inspect structured output.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "cwd": {"type": "string"}
            },
            "required": ["command"]
        }),
        freeform_grammar: None,
    }];
    ProviderTurnRequest {
        dispatch_guard: None,
        continuation_scope_id: None,
        provider_session_id: None,
        prompt_frame: ProviderPromptFrame::plain("You are a repository coding assistant."),
        conversation: vec![
            ConversationMessage::UserText("Inspect the budget estimator.".into()),
            ConversationMessage::AssistantBlocks(vec![ModelBlock::ToolUse {
                id: "call-1".into(),
                name: "ExecCommand".into(),
                input: json!({"command": "rg token_estimate crates/"}),
                kind: ModelToolCallKind::Function,
                provider_data: None,
            }]),
            ConversationMessage::UserToolResults(vec![ToolResultBlock {
                tool_use_id: "call-1".into(),
                content:
                    r#"{"status":"success","stdout":"crates/holon-domain/src/token_estimate.rs"}"#
                        .into(),
                is_error: false,
                error: None,
            }]),
        ],
        tools,
        native_web_search: None,
        response_format: None,
    }
}

#[test]
fn llamacpp_root_url_and_eligibility_enforce_target_only_boundaries() {
    assert_eq!(
        llamacpp_root_url("http://127.0.0.1:9931/v1").as_deref(),
        Some("http://127.0.0.1:9931")
    );
    assert_eq!(
        llamacpp_root_url("http://127.0.0.1:9931").as_deref(),
        Some("http://127.0.0.1:9931")
    );
    assert_eq!(
        llamacpp_root_url("http://127.0.0.1:9931/proxy/v1/chat/completions").as_deref(),
        Some("http://127.0.0.1:9931/proxy")
    );
    assert_eq!(llamacpp_root_url("http://127.0.0.1:9931/v1?reload=1"), None);
    assert_eq!(llamacpp_root_url("http://127.0.0.1:9931/v1#frag"), None);

    assert!(is_llamacpp_token_count_eligible(
        "llamacpp",
        "http://192.168.1.50:8080/v1"
    ));
    assert!(is_llamacpp_token_count_eligible(
        "llama-local",
        "http://127.0.0.1:9931/v1"
    ));
    assert!(is_llamacpp_token_count_eligible(
        "llama-local",
        "http://localhost:9931/v1"
    ));
    // Custom non-loopback and built-in cloud providers must never receive probes.
    assert!(!is_llamacpp_token_count_eligible(
        "llama-local",
        "https://remote.example.invalid/v1"
    ));
    assert!(!is_llamacpp_token_count_eligible(
        "openai",
        "http://127.0.0.1:9931/v1"
    ));
    assert!(!is_llamacpp_token_count_eligible(
        "deepseek",
        "http://127.0.0.1:9931/v1"
    ));
}

#[tokio::test]
async fn llamacpp_counts_rendered_chat_template_and_tools_via_apply_template_and_tokenize() {
    let seen_template_body = Arc::new(Mutex::new(None::<Value>));
    let seen_tokenize_body = Arc::new(Mutex::new(None::<Value>));
    let seen_template_clone = seen_template_body.clone();
    let seen_tokenize_clone = seen_tokenize_body.clone();

    let app = Router::new()
        .route(
            "/apply-template",
            post(move |Json(body): Json<Value>| {
                let seen = seen_template_clone.clone();
                async move {
                    *seen.lock().unwrap() = Some(body.clone());
                    let rendered = format!(
                        "<|im_start|>system\n{}\n<tools>{}</tools><|im_end|>\n<|im_start|>assistant\n",
                        body["messages"], body["tools"]
                    );
                    Json(json!({ "prompt": rendered }))
                }
            }),
        )
        .route(
            "/tokenize",
            post(move |Json(body): Json<Value>| {
                let seen = seen_tokenize_clone.clone();
                async move {
                    *seen.lock().unwrap() = Some(body);
                    // Simulate an exact rendered count matching #5834 turn 3623.
                    Json(json!({ "tokens": vec![1u32; 60_855] }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let home = tempfile::tempdir().unwrap();
    let config = test_chat_provider_config("llamacpp", &format!("http://{addr}/v1"));
    let provider = OpenAiChatCompletionsProvider::from_resolved_runtime_config_with_context_window(
        &config,
        "qwen4-35b-a3b",
        8_192,
        Some(65_536),
        home.path(),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();

    let outcome = provider
        .count_request_input_tokens(&synthetic_multiturn_request())
        .await;
    let count = outcome.count.expect("expected exact llamacpp count");
    assert_eq!(count.input_tokens, 60_855);
    assert_eq!(
        count.source,
        ProviderInputTokenCountSource::LlamaCppTokenize
    );
    assert!(count.template_applied);
    assert_eq!(outcome.fallback_reason, None);

    let template_req = seen_template_body.lock().unwrap().clone().unwrap();
    assert_eq!(template_req["add_generation_prompt"], true);
    assert_eq!(template_req["messages"].as_array().unwrap().len(), 4);
    assert_eq!(template_req["tools"].as_array().unwrap().len(), 1);

    let tokenize_req = seen_tokenize_body.lock().unwrap().clone().unwrap();
    assert_eq!(tokenize_req["add_special"], true);
    assert_eq!(tokenize_req["parse_special"], true);
    assert!(tokenize_req["content"]
        .as_str()
        .unwrap()
        .contains("<tools>"));

    server.abort();
}

#[tokio::test]
async fn llamacpp_token_count_falls_back_on_timeout_and_404_and_refuses_redirects() {
    let apply_calls = Arc::new(AtomicUsize::new(0));
    let apply_calls_404 = apply_calls.clone();

    // Case 1: 404 latches unsupported so subsequent requests perform zero I/O.
    let not_found_app = Router::new().route(
        "/apply-template",
        post(move || {
            let calls = apply_calls_404.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                StatusCode::NOT_FOUND
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, not_found_app).await.unwrap();
    });

    let home = tempfile::tempdir().unwrap();
    let config = test_chat_provider_config("llama-local", &format!("http://{addr}/v1"));
    let provider = OpenAiChatCompletionsProvider::from_resolved_runtime_config_with_context_window(
        &config,
        "qwen4-35b-a3b",
        8_192,
        Some(65_536),
        home.path(),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();
    let request = synthetic_multiturn_request();
    let first = provider.count_request_input_tokens(&request).await;
    assert_eq!(first.count, None);
    assert_eq!(
        first.fallback_reason.as_deref(),
        Some("endpoint_unsupported")
    );
    let second = provider.count_request_input_tokens(&request).await;
    assert_eq!(second.count, None);
    assert_eq!(
        second.fallback_reason.as_deref(),
        Some("endpoint_unsupported")
    );
    assert_eq!(
        apply_calls.load(Ordering::SeqCst),
        1,
        "unsupported endpoint must be cached after first 404"
    );
    server.abort();

    // Case 2: Timeout returns quickly with fallback_reason="timeout".
    let slow_app = Router::new().route(
        "/apply-template",
        post(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Json(json!({ "prompt": "slow" }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, slow_app).await.unwrap();
    });
    let config = test_chat_provider_config("llamacpp", &format!("http://{addr}/v1"));
    let provider = OpenAiChatCompletionsProvider::from_resolved_runtime_config_with_context_window(
        &config,
        "qwen4-35b-a3b",
        8_192,
        Some(65_536),
        home.path(),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap()
    .with_token_count_timeout(Duration::from_millis(80));
    let timed_out = provider.count_request_input_tokens(&request).await;
    assert_eq!(timed_out.count, None);
    assert_eq!(timed_out.fallback_reason.as_deref(), Some("timeout"));
    server.abort();

    // Case 3: Redirects are never followed (never forward input elsewhere).
    let redirected_target_hits = Arc::new(AtomicUsize::new(0));
    let target_hits_clone = redirected_target_hits.clone();
    let redirect_app = Router::new()
        .route(
            "/apply-template",
            post(|| async { Redirect::temporary("/other-host-target") }),
        )
        .route(
            "/other-host-target",
            post(move || {
                let hits = target_hits_clone.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "prompt": "should-never-run" }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, redirect_app).await.unwrap();
    });
    let counter = LlamaCppTokenCounter::with_timeout(Duration::from_secs(1));
    let outcome = counter
        .count_chat_request_tokens(
            "llamacpp",
            &format!("http://{addr}/v1"),
            &json!({"messages": [{"role": "user", "content": "secret prompt"}]}),
            &["max_tokens"],
            &[],
            None,
        )
        .await;
    assert_eq!(outcome.count, None);
    assert_eq!(
        outcome.fallback_reason.as_deref(),
        Some("redirect_rejected")
    );
    assert_eq!(redirected_target_hits.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn built_in_cloud_providers_never_probe_llamacpp_tokenize() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let app = Router::new().route(
        "/apply-template",
        post(move || {
            let hits = hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "prompt": "unexpected" }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let home = tempfile::tempdir().unwrap();
    let config = test_chat_provider_config("openai", &format!("http://{addr}/v1"));
    let provider = OpenAiChatCompletionsProvider::from_resolved_runtime_config_with_context_window(
        &config,
        "gpt-4o",
        8_192,
        Some(128_000),
        home.path(),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();
    let outcome = provider
        .count_request_input_tokens(&synthetic_multiturn_request())
        .await;
    assert_eq!(outcome.count, None);
    assert_eq!(
        outcome.fallback_reason.as_deref(),
        Some("provider_count_not_enabled")
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    server.abort();
}
