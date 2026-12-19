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

use super::support::{
    context_config, continuation_ready_context_config, public_tools_prompt_budget_estimated_tokens,
};
use super::turns::publish_committed_history_fixture;

fn tool_round_context_config(workspace: &tempfile::TempDir) -> crate::context::ContextConfig {
    let mut cfg = continuation_ready_context_config(workspace, 64_000);
    cfg.compaction_trigger_estimated_tokens = cfg.prompt_budget_estimated_tokens;
    cfg.compaction_keep_recent_estimated_tokens = 32_000;
    cfg
}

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
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "mid-stream context overflow must fail closed with zero replay"
    );
    let events = runtime.storage().read_recent_events(50).unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "turn_context_length_recovery"),
        "mid-stream failure must remain fail-closed without turn_context_length_recovery"
    );
    let exceeded = events
        .iter()
        .find(|event| event.kind == "turn_context_length_exceeded")
        .expect("mid-stream context overflow must emit turn_context_length_exceeded");
    assert_eq!(exceeded.data["recovery_phase"], "not_retried");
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

fn anthropic_tool_use_sse(msg_id: &str, tool_use_id: &str, cmd: &str) -> String {
    let input_json = serde_json::to_string(&json!({ "cmd": cmd })).unwrap();
    let delta = serde_json::to_string(&json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": {
            "type": "input_json_delta",
            "partial_json": input_json,
        }
    }))
    .unwrap();
    format!(
        "event: message_start\n\
data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"{msg_id}\",\"content\":[],\"usage\":{{\"input_tokens\":512,\"output_tokens\":0}}}}}}\n\n\
event: content_block_start\n\
data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{tool_use_id}\",\"name\":\"ExecCommand\",\"input\":{{}}}}}}\n\n\
event: content_block_delta\n\
data: {delta}\n\n\
event: content_block_stop\n\
data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
event: message_delta\n\
data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"output_tokens\":20}}}}\n\n\
event: message_stop\n\
data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

fn anthropic_text_sse(msg_id: &str, text: &str, stop_reason: &str) -> String {
    let delta = serde_json::to_string(&json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": {
            "type": "text_delta",
            "text": text,
        }
    }))
    .unwrap();
    format!(
        "event: message_start\n\
data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"{msg_id}\",\"content\":[],\"usage\":{{\"input_tokens\":512,\"output_tokens\":0}}}}}}\n\n\
event: content_block_start\n\
data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
event: content_block_delta\n\
data: {delta}\n\n\
event: content_block_stop\n\
data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
event: message_delta\n\
data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"{stop_reason}\"}},\"usage\":{{\"output_tokens\":16}}}}\n\n\
event: message_stop\n\
data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

fn codex_tool_call_sse(resp_id: &str, call_id: &str, cmd: &str) -> String {
    let args = serde_json::to_string(&json!({ "cmd": cmd })).unwrap();
    let completed = serde_json::to_string(&json!({
        "type": "response.completed",
        "response": {
            "id": resp_id,
            "status": "completed",
            "usage": { "input_tokens": 512, "output_tokens": 20 },
            "output": [{
                "type": "function_call",
                "id": format!("fc_{call_id}"),
                "call_id": call_id,
                "name": "ExecCommand",
                "arguments": args,
            }]
        }
    }))
    .unwrap();
    format!(
        "data: {{\"type\":\"response.created\",\"response\":{{\"id\":\"{resp_id}\",\"status\":\"in_progress\"}}}}\n\n\
data: {completed}\n\n"
    )
}

fn codex_text_sse(resp_id: &str, text: &str) -> String {
    let completed = serde_json::to_string(&json!({
        "type": "response.completed",
        "response": {
            "id": resp_id,
            "status": "completed",
            "usage": { "input_tokens": 512, "output_tokens": 12 },
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": text,
                }]
            }]
        }
    }))
    .unwrap();
    format!(
        "data: {{\"type\":\"response.created\",\"response\":{{\"id\":\"{resp_id}\",\"status\":\"in_progress\"}}}}\n\n\
data: {completed}\n\n"
    )
}

fn assert_anthropic_tool_pairing(body: &serde_json::Value) {
    let messages = body["messages"].as_array().expect("messages array");
    let mut use_ids = Vec::new();
    let mut result_ids = Vec::new();
    for msg in messages {
        if let Some(blocks) = msg["content"].as_array() {
            for block in blocks {
                match block["type"].as_str() {
                    Some("tool_use") => {
                        use_ids.push(block["id"].as_str().unwrap().to_string());
                    }
                    Some("tool_result") => {
                        result_ids.push(block["tool_use_id"].as_str().unwrap().to_string());
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(
        use_ids, result_ids,
        "Anthropic tool_use / tool_result pairing must remain exact"
    );
}

fn assert_codex_tool_pairing(body: &serde_json::Value) {
    let input = body["input"].as_array().expect("input array");
    let mut call_ids = Vec::new();
    let mut output_ids = Vec::new();
    for item in input {
        match item["type"].as_str() {
            Some("function_call") => {
                call_ids.push(item["call_id"].as_str().unwrap().to_string());
            }
            Some("function_call_output") => {
                output_ids.push(item["call_id"].as_str().unwrap().to_string());
            }
            _ => {}
        }
    }
    assert_eq!(
        call_ids, output_ids,
        "Codex function_call / function_call_output pairing must remain exact"
    );
}

fn anthropic_tool_result_content(body: &serde_json::Value, tool_use_id: &str) -> Option<String> {
    body["messages"].as_array()?.iter().find_map(|msg| {
        msg["content"].as_array()?.iter().find_map(|block| {
            (block["type"] == "tool_result" && block["tool_use_id"] == tool_use_id)
                .then(|| block["content"].as_str().map(ToString::to_string))
                .flatten()
        })
    })
}

fn codex_tool_output_content(body: &serde_json::Value, call_id: &str) -> Option<String> {
    body["input"].as_array()?.iter().find_map(|item| {
        (item["type"] == "function_call_output" && item["call_id"] == call_id)
            .then(|| item["output"].as_str().map(ToString::to_string))
            .flatten()
    })
}

fn large_exec_cmd(counter_file: &str, tag: &str, repeats: usize) -> String {
    format!(
        "printf '1\\n' >> {counter_file} && awk 'BEGIN{{for(i=0;i<{repeats};i++) printf \"{tag}_%04d \", i}}'"
    )
}

#[tokio::test]
async fn anthropic_single_round_tool_overflow_recovers_with_structured_receipt_and_persists_next_round(
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let calls_for_server = calls.clone();
    let bodies_for_server = bodies.clone();
    let cmd_r1 = large_exec_cmd("count_a_single_r1.txt", "ANTHROPIC_SINGLE_R1", 1200);
    let cmd_r2 = "printf '1\\n' >> count_a_single_r2.txt && printf 'ANTHROPIC_SINGLE_R2_OK'";
    let base_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move |body: Bytes| {
            let calls = calls_for_server.clone();
            let bodies = bodies_for_server.clone();
            let cmd_r1 = cmd_r1.clone();
            async move {
                bodies.lock().unwrap().push(body.to_vec());
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_r1", "toolu_single_1", &cmd_r1),
                    )
                        .into_response(),
                    // MiniMax-style HTTP 400 without standalone code field.
                    1 => (
                        StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"type":"error","error":{"type":"invalid_request_error","message":"invalid params, context window exceeds limit (2013)"}}"#,
                    )
                        .into_response(),
                    2 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_r2_recovered", "toolu_single_2", cmd_r2),
                    )
                        .into_response(),
                    _ => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_text_sse(
                            "msg_r3_final",
                            "Anthropic single-round recovery finished",
                            "end_turn",
                        ),
                    )
                        .into_response(),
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
        tool_round_context_config(&workspace),
    )
    .unwrap();

    runtime
        .process_interactive_message(
            &operator_prompt("run single-round anthropic overflow recovery"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 4);
    assert!(
        bodies[2].len() < bodies[1].len(),
        "recovery retry ({}) must be strictly smaller than rejected request ({})",
        bodies[2].len(),
        bodies[1].len()
    );
    let r2_rejected: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    let r2_retry: serde_json::Value = serde_json::from_slice(&bodies[2]).unwrap();
    let r3_next: serde_json::Value = serde_json::from_slice(&bodies[3]).unwrap();
    assert_anthropic_tool_pairing(&r2_rejected);
    assert_anthropic_tool_pairing(&r2_retry);
    assert_anthropic_tool_pairing(&r3_next);

    let retry_receipt_raw =
        anthropic_tool_result_content(&r2_retry, "toolu_single_1").expect("toolu_single_1 receipt");
    let retry_receipt: serde_json::Value = serde_json::from_str(&retry_receipt_raw)
        .expect("single-round compacted tool result must be valid JSON, not raw-truncated");
    assert_eq!(retry_receipt["provider_projection_truncated"], json!(true));
    assert!(
        !retry_receipt_raw.contains("ANTHROPIC_SINGLE_R1_1199"),
        "tail of huge R1 output must be compacted away on retry"
    );

    let r3_r1_raw =
        anthropic_tool_result_content(&r3_next, "toolu_single_1").expect("toolu_single_1 in R3");
    assert!(
        serde_json::from_str::<serde_json::Value>(&r3_r1_raw).is_ok(),
        "R1 receipt must stay valid JSON in next tool round"
    );
    assert!(
        !r3_r1_raw.contains("ANTHROPIC_SINGLE_R1_1199"),
        "compacted R1 output must not re-expand in next tool round"
    );
    let r3_r2_raw =
        anthropic_tool_result_content(&r3_next, "toolu_single_2").expect("toolu_single_2 in R3");
    assert!(
        r3_r2_raw.contains("ANTHROPIC_SINGLE_R2_OK"),
        "fresh R2 tool output must be present in next tool round"
    );

    assert_eq!(
        std::fs::read_to_string(workspace.path().join("count_a_single_r1.txt"))
            .unwrap()
            .lines()
            .count(),
        1,
        "Tool 1 must execute exactly once"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("count_a_single_r2.txt"))
            .unwrap()
            .lines()
            .count(),
        1,
        "Tool 2 must execute exactly once"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.storage().read_recent_events(128).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|e| e.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn anthropic_multi_round_http_413_recovers_and_keeps_folded_history_next_tool_round() {
    let calls = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let calls_for_server = calls.clone();
    let bodies_for_server = bodies.clone();
    let cmd_r1 = large_exec_cmd("count_a_multi_r1.txt", "ANTHROPIC_MULTI_R1", 700);
    let cmd_r2 = large_exec_cmd("count_a_multi_r2.txt", "ANTHROPIC_MULTI_R2", 700);
    let cmd_r3 = large_exec_cmd("count_a_multi_r3.txt", "ANTHROPIC_MULTI_R3", 700);
    let cmd_r4 = "printf '1\\n' >> count_a_multi_r4.txt && printf 'ANTHROPIC_MULTI_R4_FRESH'";
    let base_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move |body: Bytes| {
            let calls = calls_for_server.clone();
            let bodies = bodies_for_server.clone();
            let cmd_r1 = cmd_r1.clone();
            let cmd_r2 = cmd_r2.clone();
            let cmd_r3 = cmd_r3.clone();
            async move {
                bodies.lock().unwrap().push(body.to_vec());
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_m1", "toolu_m1", &cmd_r1),
                    )
                        .into_response(),
                    1 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_m2", "toolu_m2", &cmd_r2),
                    )
                        .into_response(),
                    2 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_m3", "toolu_m3", &cmd_r3),
                    )
                        .into_response(),
                    // Pre-stream HTTP 413 with explicit input context overflow wording.
                    3 => (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#,
                    )
                        .into_response(),
                    4 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_m4_recovered", "toolu_m4", cmd_r4),
                    )
                        .into_response(),
                    5 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_text_sse(
                            "msg_m5_checkpoint",
                            "Progress checkpoint after tool 4.",
                            "end_turn",
                        ),
                    )
                        .into_response(),
                    _ => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_text_sse(
                            "msg_m6_final",
                            "Anthropic multi-round recovery finished",
                            "end_turn",
                        ),
                    )
                        .into_response(),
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
        tool_round_context_config(&workspace),
    )
    .unwrap();

    runtime
        .process_interactive_message(
            &operator_prompt("run multi-round anthropic 413 recovery"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    // Dispatches: R1, R2, R3, R4(413), R4(retry 200 -> tool 4), R5(compacted + checkpoint), R6(final).
    assert_eq!(calls.load(Ordering::SeqCst), 7);
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 7);
    assert!(
        bodies[4].len() < bodies[3].len(),
        "recovery retry ({}) must be strictly smaller than rejected R4 ({})",
        bodies[4].len(),
        bodies[3].len()
    );
    let r4_retry: serde_json::Value = serde_json::from_slice(&bodies[4]).unwrap();
    let r5_next: serde_json::Value = serde_json::from_slice(&bodies[5]).unwrap();
    let r6_final: serde_json::Value = serde_json::from_slice(&bodies[6]).unwrap();
    assert_anthropic_tool_pairing(&r4_retry);
    assert_anthropic_tool_pairing(&r5_next);
    assert_anthropic_tool_pairing(&r6_final);

    let r4_retry_text = String::from_utf8_lossy(&bodies[4]);
    let r5_next_text = String::from_utf8_lossy(&bodies[5]);
    let r6_final_text = String::from_utf8_lossy(&bodies[6]);
    assert!(
        !r4_retry_text.contains("ANTHROPIC_MULTI_R1_0699"),
        "folded R1 must not appear on recovery retry"
    );
    assert!(
        !r5_next_text.contains("ANTHROPIC_MULTI_R1_0699"),
        "folded R1 must not re-expand in R5"
    );
    assert!(
        !r5_next_text.contains("ANTHROPIC_MULTI_R2_0699"),
        "folded R2 must not re-expand in R5"
    );
    assert!(
        !r6_final_text.contains("ANTHROPIC_MULTI_R1_0699")
            && !r6_final_text.contains("ANTHROPIC_MULTI_R2_0699"),
        "folded R1/R2 must remain compacted in R6 as well"
    );
    assert!(
        r5_next_text.contains("ANTHROPIC_MULTI_R4_FRESH"),
        "fresh R4 tool output must appear in R5"
    );
    assert!(
        bodies[5].len() < bodies[3].len() && bodies[6].len() < bodies[3].len(),
        "post-recovery rounds (R5={}, R6={}) must stay smaller than rejected pre-compaction R4 ({})",
        bodies[5].len(),
        bodies[6].len(),
        bodies[3].len()
    );

    for file in [
        "count_a_multi_r1.txt",
        "count_a_multi_r2.txt",
        "count_a_multi_r3.txt",
        "count_a_multi_r4.txt",
    ] {
        assert_eq!(
            std::fs::read_to_string(workspace.path().join(file))
                .unwrap()
                .lines()
                .count(),
            1,
            "{file} must execute exactly once"
        );
    }
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.storage().read_recent_events(128).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|e| e.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn openai_codex_single_round_http_400_recovers_and_persists_structured_receipt_next_round() {
    let calls = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let calls_for_server = calls.clone();
    let bodies_for_server = bodies.clone();
    let cmd_r1 = large_exec_cmd("count_c_single_r1.txt", "CODEX_SINGLE_R1", 1200);
    let cmd_r2 = "printf '1\\n' >> count_c_single_r2.txt && printf 'CODEX_SINGLE_R2_OK'";
    let base_url = spawn_mock_server(Router::new().route(
        "/codex/responses",
        post(move |body: Bytes| {
            let calls = calls_for_server.clone();
            let bodies = bodies_for_server.clone();
            let cmd_r1 = cmd_r1.clone();
            async move {
                bodies.lock().unwrap().push(body.to_vec());
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_tool_call_sse("resp_c1", "call_c_single_1", &cmd_r1),
                    )
                        .into_response(),
                    1 => (
                        StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"error":{"code":"context_length_exceeded","message":"Your input exceeds the context window of this model."}}"#,
                    )
                        .into_response(),
                    2 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_tool_call_sse("resp_c2_recovered", "call_c_single_2", cmd_r2),
                    )
                        .into_response(),
                    _ => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_text_sse("resp_c3_final", "Codex single-round recovery finished"),
                    )
                        .into_response(),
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
        tool_round_context_config(&workspace),
    )
    .unwrap();

    runtime
        .process_interactive_message(
            &operator_prompt("run single-round codex overflow recovery"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 4);
    assert!(bodies[2].len() < bodies[1].len());
    let r2_rejected: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    let r2_retry: serde_json::Value = serde_json::from_slice(&bodies[2]).unwrap();
    let r3_next: serde_json::Value = serde_json::from_slice(&bodies[3]).unwrap();
    assert_codex_tool_pairing(&r2_rejected);
    assert_codex_tool_pairing(&r2_retry);
    assert_codex_tool_pairing(&r3_next);

    let retry_output_raw =
        codex_tool_output_content(&r2_retry, "call_c_single_1").expect("call_c_single_1 receipt");
    let retry_receipt: serde_json::Value = serde_json::from_str(&retry_output_raw)
        .expect("Codex compacted receipt must be valid JSON");
    assert_eq!(retry_receipt["provider_projection_truncated"], json!(true));
    assert!(!retry_output_raw.contains("CODEX_SINGLE_R1_1199"));

    let r3_r1_raw =
        codex_tool_output_content(&r3_next, "call_c_single_1").expect("call_c_single_1 in R3");
    assert!(!r3_r1_raw.contains("CODEX_SINGLE_R1_1199"));
    let r3_r2_raw =
        codex_tool_output_content(&r3_next, "call_c_single_2").expect("call_c_single_2 in R3");
    assert!(r3_r2_raw.contains("CODEX_SINGLE_R2_OK"));

    assert_eq!(
        std::fs::read_to_string(workspace.path().join("count_c_single_r1.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("count_c_single_r2.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.storage().read_recent_events(128).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|e| e.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn openai_codex_multi_round_http_413_recovers_and_keeps_folded_history_next_tool_round() {
    let calls = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let calls_for_server = calls.clone();
    let bodies_for_server = bodies.clone();
    let cmd_r1 = large_exec_cmd("count_c_multi_r1.txt", "CODEX_MULTI_R1", 700);
    let cmd_r2 = large_exec_cmd("count_c_multi_r2.txt", "CODEX_MULTI_R2", 700);
    let cmd_r3 = large_exec_cmd("count_c_multi_r3.txt", "CODEX_MULTI_R3", 700);
    let cmd_r4 = "printf '1\\n' >> count_c_multi_r4.txt && printf 'CODEX_MULTI_R4_FRESH'";
    let base_url = spawn_mock_server(Router::new().route(
        "/codex/responses",
        post(move |body: Bytes| {
            let calls = calls_for_server.clone();
            let bodies = bodies_for_server.clone();
            let cmd_r1 = cmd_r1.clone();
            let cmd_r2 = cmd_r2.clone();
            let cmd_r3 = cmd_r3.clone();
            async move {
                bodies.lock().unwrap().push(body.to_vec());
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_tool_call_sse("resp_cm1", "call_cm1", &cmd_r1),
                    )
                        .into_response(),
                    1 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_tool_call_sse("resp_cm2", "call_cm2", &cmd_r2),
                    )
                        .into_response(),
                    2 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_tool_call_sse("resp_cm3", "call_cm3", &cmd_r3),
                    )
                        .into_response(),
                    3 => (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"error":{"code":"context_length_exceeded","message":"Your input exceeds the context window of this model."}}"#,
                    )
                        .into_response(),
                    4 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_tool_call_sse("resp_cm4_recovered", "call_cm4", cmd_r4),
                    )
                        .into_response(),
                    5 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_text_sse("resp_cm5_checkpoint", "Codex checkpoint after tool 4."),
                    )
                        .into_response(),
                    _ => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        codex_text_sse("resp_cm6_final", "Codex multi-round recovery finished"),
                    )
                        .into_response(),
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
        tool_round_context_config(&workspace),
    )
    .unwrap();

    runtime
        .process_interactive_message(
            &operator_prompt("run multi-round codex 413 recovery"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    // Dispatches: R1, R2, R3, R4(413), R4(retry 200 -> tool 4), R5(compacted + checkpoint), R6(final).
    assert_eq!(calls.load(Ordering::SeqCst), 7);
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 7);
    assert!(bodies[4].len() < bodies[3].len());
    let r4_retry: serde_json::Value = serde_json::from_slice(&bodies[4]).unwrap();
    let r5_next: serde_json::Value = serde_json::from_slice(&bodies[5]).unwrap();
    let r6_final: serde_json::Value = serde_json::from_slice(&bodies[6]).unwrap();
    assert_codex_tool_pairing(&r4_retry);
    assert_codex_tool_pairing(&r5_next);
    assert_codex_tool_pairing(&r6_final);

    let r4_retry_text = String::from_utf8_lossy(&bodies[4]);
    let r5_next_text = String::from_utf8_lossy(&bodies[5]);
    let r6_final_text = String::from_utf8_lossy(&bodies[6]);
    assert!(!r4_retry_text.contains("CODEX_MULTI_R1_0699"));
    assert!(!r5_next_text.contains("CODEX_MULTI_R1_0699"));
    assert!(!r5_next_text.contains("CODEX_MULTI_R2_0699"));
    assert!(
        !r6_final_text.contains("CODEX_MULTI_R1_0699")
            && !r6_final_text.contains("CODEX_MULTI_R2_0699")
    );
    assert!(r5_next_text.contains("CODEX_MULTI_R4_FRESH"));
    assert!(bodies[5].len() < bodies[3].len() && bodies[6].len() < bodies[3].len());

    for file in [
        "count_c_multi_r1.txt",
        "count_c_multi_r2.txt",
        "count_c_multi_r3.txt",
        "count_c_multi_r4.txt",
    ] {
        assert_eq!(
            std::fs::read_to_string(workspace.path().join(file))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.storage().read_recent_events(128).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|e| e.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn bigmodel_200_sse_model_context_window_exceeded_empty_and_nonempty_semantics() {
    // Subcase A: HTTP 200 SSE empty output with stop_reason=model_context_window_exceeded
    // must produce fail-fast context_length_exceeded with zero retry and zero route fallback.
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let backup_calls = Arc::new(AtomicUsize::new(0));
    let primary_calls_srv = primary_calls.clone();
    let backup_calls_srv = backup_calls.clone();
    let primary_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = primary_calls_srv.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let sse = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_bm_empty\",\"content\":[],\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}}\n\n",
                    "event: message_delta\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"model_context_window_exceeded\"},\"usage\":{\"output_tokens\":0}}\n\n",
                    "event: message_stop\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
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
    let backup_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = backup_calls_srv.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    anthropic_text_sse("msg_backup", "unexpected backup reply", "end_turn"),
                )
            }
        }),
    ))
    .await;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let primary_cfg = anthropic_runtime_config(primary_url);
    let backup_cfg = anthropic_runtime_config(backup_url);
    let primary = AnthropicProvider::from_runtime_config_with_context_window(
        &primary_cfg,
        "glm-4.6v",
        4_096,
        Some(128_000),
        dir.path(),
        true,
    )
    .unwrap();
    let backup = AnthropicProvider::from_runtime_config_with_context_window(
        &backup_cfg,
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        dir.path(),
        true,
    )
    .unwrap();
    let fallback = Arc::new(FallbackProvider::new(
        vec![
            ProviderCandidate {
                model_ref: "bigmodel@default/glm-4.6v".into(),
                provider_name: "bigmodel".into(),
                transport_id: Some("anthropic_messages"),
                resolved_image_input: true,
                provider: Arc::new(primary),
            },
            ProviderCandidate {
                model_ref: "anthropic@default/claude-sonnet-4-6".into(),
                provider_name: "anthropic".into(),
                transport_id: Some("anthropic_messages"),
                resolved_image_input: true,
                provider: Arc::new(backup),
            },
        ],
        |_| {},
    ));
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        fallback,
        "default".into(),
        context_config(),
    )
    .unwrap();
    seed_oversized_recent_history(&runtime).await;

    runtime
        .process_interactive_message(
            &operator_prompt("bigmodel empty 200 sse context window exceeded"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        1,
        "BigModel 200 SSE empty model_context_window_exceeded must not retry as empty_response"
    );
    assert_eq!(
        backup_calls.load(Ordering::SeqCst),
        0,
        "already-opened stream context overflow must not fall back to another route"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Aborted)
    );
    let events = runtime.storage().read_recent_events(64).unwrap();
    assert!(!events
        .iter()
        .any(|e| e.kind == "turn_context_length_recovery"));
    let exceeded = events
        .iter()
        .find(|e| e.kind == "turn_context_length_exceeded")
        .expect("must emit turn_context_length_exceeded diagnostic");
    assert_eq!(exceeded.data["recovery_phase"], "not_retried");

    // Subcase B: HTTP 200 SSE with existing text content and stop_reason=model_context_window_exceeded
    // preserves existing output semantics without replaying as context-overflow retry.
    let partial_calls = Arc::new(AtomicUsize::new(0));
    let partial_calls_srv = partial_calls.clone();
    let partial_url = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = partial_calls_srv.clone();
            async move {
                let attempt = calls.fetch_add(1, Ordering::SeqCst);
                let sse = if attempt == 0 {
                    anthropic_text_sse(
                        "msg_bm_partial",
                        "Partial BigModel output preserved.",
                        "model_context_window_exceeded",
                    )
                } else {
                    anthropic_text_sse("msg_bm_cont", "Finished continuation.", "end_turn")
                };
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    sse,
                )
            }
        }),
    ))
    .await;
    let dir2 = tempdir().unwrap();
    let workspace2 = tempdir().unwrap();
    let partial_cfg = anthropic_runtime_config(partial_url);
    let partial_provider = AnthropicProvider::from_runtime_config_with_context_window(
        &partial_cfg,
        "glm-4.6v",
        4_096,
        Some(128_000),
        dir2.path(),
        true,
    )
    .unwrap();
    let partial_runtime = RuntimeHandle::new(
        "default",
        dir2.path().to_path_buf(),
        workspace2.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        single_candidate_fallback(
            "bigmodel",
            "bigmodel@default/glm-4.6v",
            "anthropic_messages",
            Arc::new(partial_provider),
        ),
        "default".into(),
        tool_round_context_config(&workspace2),
    )
    .unwrap();
    partial_runtime
        .process_interactive_message(
            &operator_prompt("bigmodel partial 200 sse preserves output"),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();
    let partial_state = partial_runtime.agent_state().await.unwrap();
    assert_eq!(
        partial_state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    assert!(
        partial_state
            .last_turn_terminal
            .as_ref()
            .and_then(|t| t.last_assistant_message.as_deref())
            .is_some_and(|text| text.contains("Partial BigModel output preserved.")),
        "existing content must preserve output semantics"
    );
    let partial_events = partial_runtime.storage().read_recent_events(64).unwrap();
    assert!(!partial_events
        .iter()
        .any(|e| e.kind == "turn_context_length_recovery"));
    assert!(!partial_events
        .iter()
        .any(|e| e.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn zero_retry_when_unshrinkable_or_shrunk_still_over_budget() {
    // Subcase A: unshrinkable (no recent history to drop on round 1) -> zero retry.
    let calls_a = Arc::new(AtomicUsize::new(0));
    let calls_a_srv = calls_a.clone();
    let url_a = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = calls_a_srv.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::BAD_REQUEST,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 150000 tokens > 128000 maximum"}}"#,
                )
            }
        }),
    ))
    .await;
    let dir_a = tempdir().unwrap();
    let ws_a = tempdir().unwrap();
    let provider_a = AnthropicProvider::from_runtime_config_with_context_window(
        &anthropic_runtime_config(url_a),
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        dir_a.path(),
        true,
    )
    .unwrap();
    let rt_a = RuntimeHandle::new(
        "default",
        dir_a.path().to_path_buf(),
        ws_a.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        single_candidate_fallback(
            "anthropic",
            "anthropic@default/claude-sonnet-4-6",
            "anthropic_messages",
            Arc::new(provider_a),
        ),
        "default".into(),
        context_config(),
    )
    .unwrap();
    rt_a.process_interactive_message(
        &operator_prompt("unshrinkable request"),
        LoopControlOptions {
            max_tool_rounds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(calls_a.load(Ordering::SeqCst), 1);
    let events_a = rt_a.storage().read_recent_events(64).unwrap();
    assert!(!events_a
        .iter()
        .any(|e| e.kind == "turn_context_length_recovery"));
    let exceeded_a = events_a
        .iter()
        .find(|e| e.kind == "turn_context_length_exceeded")
        .expect("unshrinkable must emit turn_context_length_exceeded");
    assert_eq!(exceeded_a.data["recovery_phase"], "not_retried");

    // Subcase B: candidate shrinks recent_turns, but provider window is still too small to fit -> zero retry.
    let calls_b = Arc::new(AtomicUsize::new(0));
    let calls_b_srv = calls_b.clone();
    let url_b = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = calls_b_srv.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::BAD_REQUEST,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 150000 tokens > 128000 maximum"}}"#,
                )
            }
        }),
    ))
    .await;
    let dir_b = tempdir().unwrap();
    let ws_b = tempdir().unwrap();
    // Window too small to fit even minimum system+tools+prompt after shrinking recent_turns.
    let provider_b = AnthropicProvider::from_runtime_config_with_context_window(
        &anthropic_runtime_config(url_b),
        "claude-sonnet-4-6",
        4_096,
        Some(512),
        dir_b.path(),
        true,
    )
    .unwrap();
    let rt_b = RuntimeHandle::new(
        "default",
        dir_b.path().to_path_buf(),
        ws_b.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        single_candidate_fallback(
            "anthropic",
            "anthropic@default/claude-sonnet-4-6",
            "anthropic_messages",
            Arc::new(provider_b),
        ),
        "default".into(),
        context_config(),
    )
    .unwrap();
    seed_oversized_recent_history(&rt_b).await;
    rt_b.process_interactive_message(
        &operator_prompt("shrunk still over budget"),
        LoopControlOptions {
            max_tool_rounds: None,
        },
    )
    .await
    .unwrap();
    // Local preflight rejects before HTTP send (0 HTTP calls) and emits turn_context_length_exceeded without retry.
    assert_eq!(calls_b.load(Ordering::SeqCst), 0);
    let events_b = rt_b.storage().read_recent_events(64).unwrap();
    assert!(!events_b
        .iter()
        .any(|e| e.kind == "turn_context_length_recovery"));
    let exceeded_b = events_b
        .iter()
        .find(|e| e.kind == "turn_context_length_exceeded")
        .expect("preflight over-budget must emit turn_context_length_exceeded");
    assert_eq!(exceeded_b.data["recovery_phase"], "not_retried");
}

#[tokio::test]
async fn distinguishes_retry_failed_vs_post_recovery_overflow_and_next_turn_isolation() {
    // Subcase A: single recovery retry itself is rejected -> recovery_retry_failed, total calls == 2.
    let calls_a = Arc::new(AtomicUsize::new(0));
    let calls_a_srv = calls_a.clone();
    let url_a = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = calls_a_srv.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::BAD_REQUEST,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 150000 tokens > 128000 maximum"}}"#,
                )
            }
        }),
    ))
    .await;
    let dir_a = tempdir().unwrap();
    let ws_a = tempdir().unwrap();
    let provider_a = AnthropicProvider::from_runtime_config_with_context_window(
        &anthropic_runtime_config(url_a),
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        dir_a.path(),
        true,
    )
    .unwrap();
    let rt_a = RuntimeHandle::new(
        "default",
        dir_a.path().to_path_buf(),
        ws_a.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        single_candidate_fallback(
            "anthropic",
            "anthropic@default/claude-sonnet-4-6",
            "anthropic_messages",
            Arc::new(provider_a),
        ),
        "default".into(),
        context_config(),
    )
    .unwrap();
    seed_oversized_recent_history(&rt_a).await;
    rt_a.process_interactive_message(
        &operator_prompt("retry also rejected"),
        LoopControlOptions {
            max_tool_rounds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(calls_a.load(Ordering::SeqCst), 2);
    let events_a = rt_a.storage().read_recent_events(64).unwrap();
    assert_eq!(
        events_a
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        1
    );
    let exceeded_a = events_a
        .iter()
        .find(|e| e.kind == "turn_context_length_exceeded")
        .expect("rejected retry must emit turn_context_length_exceeded");
    assert_eq!(exceeded_a.data["recovery_phase"], "recovery_retry_failed");
    assert_eq!(
        exceeded_a.data["reason"],
        "the single recovery request was also rejected"
    );

    // Subcase B: recovery succeeds on round 2, then new input overflows on round 3 ->
    // zero second retry, recovery_phase == "post_recovery_overflow".
    // Subcase C (same runtime, next turn): Turn 2 does NOT inherit Turn 1's exhausted quota or constraints.
    let calls_b = Arc::new(AtomicUsize::new(0));
    let calls_b_srv = calls_b.clone();
    let cmd_t1_r1 = large_exec_cmd("count_post_r1.txt", "POST_REC_T1_R1", 1200);
    let cmd_t1_r2 = large_exec_cmd("count_post_r2.txt", "POST_REC_T1_R2", 1200);
    let cmd_t2_r1 = large_exec_cmd("count_post_t2_r1.txt", "POST_REC_T2_R1", 1200);
    let url_b = spawn_mock_server(Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = calls_b_srv.clone();
            let cmd_t1_r1 = cmd_t1_r1.clone();
            let cmd_t1_r2 = cmd_t1_r2.clone();
            let cmd_t2_r1 = cmd_t2_r1.clone();
            async move {
                match calls.fetch_add(1, Ordering::SeqCst) {
                    // Turn 1: R1 calls tool 1 -> R2 fails 400 -> R2 retry 200 calls tool 2 -> R3 fails 400 (no 2nd retry!).
                    0 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_t1_r1", "toolu_t1_1", &cmd_t1_r1),
                    )
                        .into_response(),
                    1 => (
                        StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
                    )
                        .into_response(),
                    2 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_t1_r2_ok", "toolu_t1_2", &cmd_t1_r2),
                    )
                        .into_response(),
                    3 => (
                        StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 220000 tokens > 200000 maximum"}}"#,
                    )
                        .into_response(),
                    // Turn 2: fresh turn gets its own single recovery quota (R1 tool -> R2 400 -> R2 retry 200).
                    4 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_tool_use_sse("msg_t2_r1", "toolu_t2_1", &cmd_t2_r1),
                    )
                        .into_response(),
                    5 => (
                        StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"type":"error","error":{"type":"invalid_request_error","message":"invalid params, context window exceeds limit (2013)"}}"#,
                    )
                        .into_response(),
                    _ => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        anthropic_text_sse("msg_t2_r2_ok", "Turn 2 recovered independently", "end_turn"),
                    )
                        .into_response(),
                }
            }
        }),
    ))
    .await;
    let dir_b = tempdir().unwrap();
    let ws_b = tempdir().unwrap();
    let provider_b = AnthropicProvider::from_runtime_config_with_context_window(
        &anthropic_runtime_config(url_b),
        "claude-sonnet-4-6",
        4_096,
        Some(128_000),
        dir_b.path(),
        true,
    )
    .unwrap();
    let rt_b = RuntimeHandle::new(
        "default",
        dir_b.path().to_path_buf(),
        ws_b.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        single_candidate_fallback(
            "anthropic",
            "anthropic@default/claude-sonnet-4-6",
            "anthropic_messages",
            Arc::new(provider_b),
        ),
        "default".into(),
        tool_round_context_config(&ws_b),
    )
    .unwrap();

    // Turn 1: overflows again in R3 after R2 recovery succeeded -> zero 2nd retry.
    rt_b.process_interactive_message(
        &operator_prompt("turn 1 post-recovery overflow"),
        LoopControlOptions {
            max_tool_rounds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        calls_b.load(Ordering::SeqCst),
        4,
        "Turn 1 must not dispatch a second recovery retry on R3"
    );
    let t1_state = rt_b.agent_state().await.unwrap();
    assert_eq!(
        t1_state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Aborted)
    );
    let t1_events = rt_b.storage().read_recent_events(128).unwrap();
    assert_eq!(
        t1_events
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        1
    );
    let exceeded_t1 = t1_events
        .iter()
        .find(|e| e.kind == "turn_context_length_exceeded")
        .expect("Turn 1 R3 overflow must emit turn_context_length_exceeded");
    assert_eq!(exceeded_t1.data["recovery_phase"], "post_recovery_overflow");
    assert_eq!(
        exceeded_t1.data["reason"],
        "context overflow recurred after the turn's single recovery had already succeeded"
    );

    // Turn 2: fresh turn must not inherit Turn 1's exhausted quota or compaction constraints.
    rt_b.process_interactive_message(
        &operator_prompt("turn 2 fresh quota"),
        LoopControlOptions {
            max_tool_rounds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        calls_b.load(Ordering::SeqCst),
        7,
        "Turn 2 must recover independently with its own single recovery quota"
    );
    let t2_state = rt_b.agent_state().await.unwrap();
    assert_eq!(
        t2_state.last_turn_terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    let t2_events = rt_b.storage().read_recent_events(128).unwrap();
    assert_eq!(
        t2_events
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        2,
        "Turn 2 should record its own single turn_context_length_recovery"
    );
}
