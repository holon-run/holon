//! End-to-end tests verifying pre-stream HTTP 400 context-overflow recovery
//! and mid-stream fail-closed behavior for Anthropic Messages and OpenAI Codex.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use axum::{
    body::Bytes,
    http::{header, StatusCode},
    response::IntoResponse,
    routing::post,
    Router,
};
use base64::Engine;
use serde_json::json;
use tempfile::tempdir;
use tokio::net::TcpListener;

use crate::config::{
    CredentialKind, CredentialSource, ProviderAuthConfig, ProviderEndpointId, ProviderId,
    ProviderRuntimeConfig, ProviderTransportKind, OPENAI_CODEX_CREDENTIAL_PROFILE,
};
use crate::provider::{
    fallback::{FallbackProvider, ProviderCandidate},
    AgentProvider, AnthropicProvider, OpenAiCodexProvider,
};
use crate::runtime::{LoopControlOptions, RuntimeHandle};
use crate::types::{
    AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    TurnTerminalKind,
};

use super::support::{context_config, public_tools_prompt_budget_estimated_tokens};
use super::turns::publish_committed_history_fixture;

async fn spawn_mock_server(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

fn single_candidate_fallback(
    provider_name: &str,
    model_ref: &str,
    transport_id: &'static str,
    provider: Arc<dyn AgentProvider>,
) -> Arc<FallbackProvider> {
    Arc::new(FallbackProvider::new(
        vec![ProviderCandidate {
            model_ref: model_ref.to_string(),
            provider_name: provider_name.to_string(),
            transport_id: Some(transport_id),
            resolved_image_input: true,
            provider,
        }],
        |_| {},
    ))
}

fn operator_prompt(text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: text.to_string(),
        },
    )
}

async fn seed_oversized_recent_history(runtime: &RuntimeHandle) {
    let historical_repeats =
        public_tools_prompt_budget_estimated_tokens() * 7 / 8 * 4 / "historical context".len();
    publish_committed_history_fixture(
        runtime,
        "turn-streaming-context-recovery-history",
        1,
        None,
        "historical context".repeat(historical_repeats),
    )
    .await;
}

fn anthropic_runtime_config(base_url: String) -> ProviderRuntimeConfig {
    ProviderRuntimeConfig {
        id: ProviderId::anthropic(),
        route_provider: ProviderId::anthropic(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::AnthropicMessages,
        base_url,
        auth: ProviderAuthConfig {
            source: CredentialSource::Env,
            kind: CredentialKind::ApiKey,
            ..Default::default()
        },
        headers: Default::default(),
        credential: Some("test-anthropic-key".into()),
        credential_store_path: None,
        codex_home: None,
        originator: None,
        reasoning_effort: None,
        context_management: Default::default(),
        builtin_web_search: None,
    }
}

fn codex_runtime_config(base_url: String, home: &std::path::Path) -> ProviderRuntimeConfig {
    let codex_home = home.join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#);
    let exp = (chrono::Utc::now() + chrono::Duration::hours(2)).timestamp();
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        json!({
            "account_id": "acct_test",
            "exp": exp
        })
        .to_string(),
    );
    let token = format!("{header}.{payload}.sig");
    std::fs::write(
        codex_home.join("auth.json"),
        json!({
            "tokens": {
                "access_token": token,
                "refresh_token": "refresh-token",
                "account_id": "acct_test"
            }
        })
        .to_string(),
    )
    .unwrap();
    ProviderRuntimeConfig {
        id: ProviderId::openai_codex(),
        route_provider: ProviderId::openai_codex(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::OpenAiCodexResponses,
        base_url,
        auth: ProviderAuthConfig {
            source: CredentialSource::AuthProfile,
            kind: CredentialKind::OAuth,
            profile: Some(OPENAI_CODEX_CREDENTIAL_PROFILE.into()),
            external: Some("codex_cli".into()),
            ..Default::default()
        },
        headers: Default::default(),
        credential: None,
        credential_store_path: None,
        codex_home: Some(codex_home),
        originator: Some("codex_cli_rs".into()),
        reasoning_effort: Some("low".into()),
        context_management: Default::default(),
        builtin_web_search: None,
    }
}

#[tokio::test]
async fn anthropic_pre_stream_http_400_recovers_once_via_preview_context_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let body_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let calls_for_server = calls.clone();
    let sizes_for_server = body_sizes.clone();
    let base_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move |body: Bytes| {
            let calls = calls_for_server.clone();
            let sizes = sizes_for_server.clone();
            async move {
                sizes.lock().unwrap().push(body.len());
                let attempt = calls.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    (
                        StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 150000 tokens > 128000 maximum"}}"#,
                    )
                        .into_response()
                } else {
                    let sse = concat!(
                        "event: message_start\n",
                        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_recovered\",\"content\":[],\"usage\":{\"input_tokens\":512,\"output_tokens\":0}}}\n\n",
                        "event: content_block_start\n",
                        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                        "event: content_block_delta\n",
                        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Recovered Anthropic reply\"}}\n\n",
                        "event: content_block_stop\n",
                        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                        "event: message_delta\n",
                        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":12}}\n\n",
                        "event: message_stop\n",
                        "data: {\"type\":\"message_stop\"}\n\n",
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        sse,
                    )
                        .into_response()
                }
            }
        }),
    ))
    .await;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let cfg = anthropic_runtime_config(base_url);
    let provider = AnthropicProvider::from_runtime_config_with_context_window(
        &cfg,
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        dir.path(),
        true,
    )
    .unwrap();
    let wrapped = single_candidate_fallback(
        "anthropic",
        "anthropic@default/claude-sonnet-4-6",
        "anthropic_messages",
        Arc::new(provider),
    );
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        wrapped,
        "default".into(),
        context_config(),
    )
    .unwrap();
    seed_oversized_recent_history(&runtime).await;

    runtime
        .process_interactive_message(
            &operator_prompt("recover from pre-stream anthropic 400"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let sizes = body_sizes.lock().unwrap();
    assert_eq!(sizes.len(), 2);
    assert!(
        sizes[1] < sizes[0],
        "retry request must be smaller than rejected request: {sizes:?}"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.storage().read_recent_events(50).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "turn_context_length_recovery"));
    assert!(!events
        .iter()
        .any(|event| event.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn anthropic_mid_stream_error_stays_fail_closed_without_context_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let body_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let calls_for_server = calls.clone();
    let sizes_for_server = body_sizes.clone();
    let base_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move |body: Bytes| {
            let calls = calls_for_server.clone();
            let sizes = sizes_for_server.clone();
            async move {
                sizes.lock().unwrap().push(body.len());
                calls.fetch_add(1, Ordering::SeqCst);
                let sse = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_partial\",\"content\":[]}}\n\n",
                    "event: error\n",
                    "data: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"prompt is too long\"}}\n\n",
                );
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    sse,
                )
            }
        }),
    ))
    .await;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let cfg = anthropic_runtime_config(base_url);
    let provider = AnthropicProvider::from_runtime_config_with_context_window(
        &cfg,
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        dir.path(),
        true,
    )
    .unwrap();
    let wrapped = single_candidate_fallback(
        "anthropic",
        "anthropic@default/claude-sonnet-4-6",
        "anthropic_messages",
        Arc::new(provider),
    );
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        wrapped,
        "default".into(),
        context_config(),
    )
    .unwrap();
    seed_oversized_recent_history(&runtime).await;

    runtime
        .process_interactive_message(
            &operator_prompt("mid-stream anthropic failure must not context-retry"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Aborted)
    );
    assert!(calls.load(Ordering::SeqCst) >= 1);
    let sizes = body_sizes.lock().unwrap();
    assert!(
        sizes.windows(2).all(|window| window[0] == window[1]),
        "mid-stream failure must not trigger context reduction retry: {sizes:?}"
    );
    let events = runtime.storage().read_recent_events(50).unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "turn_context_length_recovery"),
        "mid-stream failure must remain fail-closed without turn_context_length_recovery"
    );
}

#[tokio::test]
async fn openai_codex_pre_stream_http_400_recovers_once_via_preview_context_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let body_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let calls_for_server = calls.clone();
    let sizes_for_server = body_sizes.clone();
    let base_url = spawn_mock_server(Router::new().route(
        "/codex/responses",
        post(move |body: Bytes| {
            let calls = calls_for_server.clone();
            let sizes = sizes_for_server.clone();
            async move {
                sizes.lock().unwrap().push(body.len());
                let attempt = calls.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    (
                        StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"error":{"code":"context_length_exceeded","message":"Your input exceeds the context window of this model."}}"#,
                    )
                        .into_response()
                } else {
                    let sse = concat!(
                        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_ok\",\"status\":\"in_progress\"}}\n\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ok\",\"status\":\"completed\",\"usage\":{\"input_tokens\":512,\"output_tokens\":10},\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Recovered Codex reply\"}]}]}}\n\n",
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        sse,
                    )
                        .into_response()
                }
            }
        }),
    ))
    .await;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let cfg = codex_runtime_config(base_url, dir.path());
    let provider =
        OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &cfg,
            "gpt-5.4",
            4_096,
            Some(128_000),
            dir.path(),
            holon_provider::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: 0,
            },
            Some(holon_domain::model_values::ModelVerbosity::Low),
            true,
        )
        .unwrap();
    let wrapped = single_candidate_fallback(
        "openai-codex",
        "openai-codex@default/gpt-5.4",
        "openai_responses",
        Arc::new(provider),
    );
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        wrapped,
        "default".into(),
        context_config(),
    )
    .unwrap();
    seed_oversized_recent_history(&runtime).await;

    runtime
        .process_interactive_message(
            &operator_prompt("recover from pre-stream codex 400"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let sizes = body_sizes.lock().unwrap();
    assert_eq!(sizes.len(), 2);
    assert!(
        sizes[1] < sizes[0],
        "retry request must be smaller than rejected request: {sizes:?}"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.storage().read_recent_events(50).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "turn_context_length_recovery"));
    assert!(!events
        .iter()
        .any(|event| event.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn openai_codex_mid_stream_context_failure_stays_fail_closed_without_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_server = calls.clone();
    let base_url = spawn_mock_server(Router::new().route(
        "/codex/responses",
        post(move || {
            let calls = calls_for_server.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let sse = concat!(
                    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_mid\",\"status\":\"in_progress\"}}\n\n",
                    "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_mid\",\"status\":\"failed\",\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"Context window exceeded mid-stream.\"}}}\n\n",
                );
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    sse,
                )
            }
        }),
    ))
    .await;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let cfg = codex_runtime_config(base_url, dir.path());
    let provider =
        OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &cfg,
            "gpt-5.4",
            4_096,
            Some(128_000),
            dir.path(),
            holon_provider::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: 0,
            },
            Some(holon_domain::model_values::ModelVerbosity::Low),
            true,
        )
        .unwrap();
    let wrapped = single_candidate_fallback(
        "openai-codex",
        "openai-codex@default/gpt-5.4",
        "openai_responses",
        Arc::new(provider),
    );
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        wrapped,
        "default".into(),
        context_config(),
    )
    .unwrap();
    seed_oversized_recent_history(&runtime).await;

    runtime
        .process_interactive_message(
            &operator_prompt("mid-stream codex failure must fail closed"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "mid-stream context_length_exceeded must not trigger any retry"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Aborted)
    );
    let events = runtime.storage().read_recent_events(50).unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "turn_context_length_recovery"),
        "mid-stream failure must not record turn_context_length_recovery"
    );
    assert!(
        events
            .iter()
            .any(|event| event.kind == "turn_context_length_exceeded"),
        "mid-stream context_length_exceeded should terminate via context_length_exceeded handoff"
    );
}
