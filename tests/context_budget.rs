//! Runtime budget and Chat Completions recovery regressions using a loopback provider.

use std::{
    future::Future,
    process::Command,
    sync::{Arc, Mutex},
};

use anyhow::{ensure, Context, Result};
use axum::{routing::post, Json, Router};
use holon::{
    config::{AppConfig, ModelRef, ModelRouteRef, ProviderId},
    host::{AgentBootstrapExecution, RuntimeHost},
    model_catalog::{
        BuiltInModelMetadata, ModelMetadataField, ModelMetadataOrigin, ModelMetadataSource,
    },
    model_discovery::ProviderModelDiscoveryCache,
    runtime::RuntimeHandle,
    types::{AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority},
};
use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

const CHILD_MARKER: &str = "HOLON_CONTEXT_BUDGET_TEST_CHILD";
const AGENT_ID: &str = "budget-new-agent";
const PARTIAL_MODEL: &str = "opencode-go@default/budget-partial";

#[test]
fn incomplete_context_metadata_survives_initialization_tools_and_model_switches() -> Result<()> {
    run_isolated(
        "incomplete_context_metadata_survives_initialization_tools_and_model_switches",
        exercise_budget_lifecycle(),
    )
}

#[test]
fn truncated_chat_tool_batch_is_not_dispatched_or_committed() -> Result<()> {
    run_isolated(
        "truncated_chat_tool_batch_is_not_dispatched_or_committed",
        exercise_truncated_chat_tool_batch(),
    )
}

#[test]
fn llamacpp_pre_send_tokenize_compacts_before_exceeding_output_headroom() -> Result<()> {
    run_isolated(
        "llamacpp_pre_send_tokenize_compacts_before_exceeding_output_headroom",
        exercise_llamacpp_pre_send_compaction(),
    )
}

#[test]
fn llamacpp_pre_send_blocks_irreducible_request_without_sending_verbatim() -> Result<()> {
    run_isolated(
        "llamacpp_pre_send_blocks_irreducible_request_without_sending_verbatim",
        exercise_llamacpp_pre_send_budget_block(),
    )
}

#[test]
fn llamacpp_tokenize_unavailable_fallback_allows_short_requests_without_compaction() -> Result<()> {
    run_isolated(
        "llamacpp_tokenize_unavailable_fallback_allows_short_requests_without_compaction",
        exercise_llamacpp_fallback_short_request_control(),
    )
}

fn run_isolated(test_name: &str, exercise: impl Future<Output = Result<()>>) -> Result<()> {
    if std::env::var_os(CHILD_MARKER).is_none() {
        // Keep environment-based configuration and all runtime databases out of
        // both the developer's home and the other integration-test processes.
        let root = tempfile::tempdir()?;
        let home = root.path().join("holon");
        let user_home = root.path().join("user");
        let workspace = root.path().join("workspace");
        for dir in [&home, &user_home, &workspace] {
            std::fs::create_dir_all(dir)?;
        }
        let output = Command::new(std::env::current_exe()?)
            .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
            .env_clear()
            .env(CHILD_MARKER, "1")
            .env("HOLON_HOME", &home)
            .env("HOME", &user_home)
            .env("HOLON_WORKSPACE_DIR", &workspace)
            .env("RUST_MIN_STACK", "16777216")
            .current_dir(&workspace)
            .output()?;
        ensure!(
            output.status.success(),
            "isolated regression {test_name} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return Ok(());
    }

    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(16 * 1024 * 1024)
        .enable_all()
        .build()?
        .block_on(async { tokio::time::timeout(Duration::from_secs(60), exercise).await? })
}

async fn exercise_budget_lifecycle() -> Result<()> {
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                let index = {
                    let mut captured = captured.lock().unwrap();
                    let index = captured.len();
                    captured.push(body);
                    index
                };
                let (message, finish_reason) = if index == 0 {
                    (
                        json!({
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "budget-get-agent",
                                "type": "function",
                                "function": {
                                    "name": "GetAgent",
                                    "arguments": "{}"
                                }
                            }]
                        }),
                        "tool_calls",
                    )
                } else {
                    let text = match index {
                        1 => "budget initialization completed",
                        2 => "budget later turn completed",
                        3 => "budget known model completed",
                        4 => "budget unknown model completed",
                        5 => "budget discovered model completed",
                        _ => "unexpected budget request",
                    };
                    (json!({"role": "assistant", "content": text}), "stop")
                };
                Json(json!({
                    "id": format!("budget-response-{index}"),
                    "object": "chat.completion",
                    "created": 1,
                    "model": "loopback-budget-stub",
                    "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                }))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let home = std::path::PathBuf::from(std::env::var_os("HOLON_HOME").context("isolated home")?);
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec_pretty(&json!({
            "model": {"default": PARTIAL_MODEL},
            "models": {"catalog": {
                "opencode-go/budget-partial": {
                    "display_name": "Partial config budget fixture"
                },
                "opencode-go/budget-known": {"context_window_tokens": 256_000}
            }},
            "runtime": {"disable_provider_fallback": true, "max_output_tokens": 777},
            "providers": {"opencode-go": {
                "transport": "openai_chat_completions",
                "base_url": format!("http://{address}/v1"),
                "auth": {"source": "none", "kind": "none"}
            }}
        }))?,
    )?;
    let mut config = AppConfig::load()?;
    assert_eq!(config.home_dir, home);
    assert_eq!(config.prompt_budget_estimated_tokens, 128_000);
    assert_eq!(config.compaction_trigger_estimated_tokens, 108_800);
    assert_eq!(config.compaction_keep_recent_estimated_tokens, 41_344);

    // Synthetic metadata keeps this regression independent of catalog updates.
    let discovered = BuiltInModelMetadata {
        advertised_metadata: None,
        model_ref: ModelRef::parse("opencode-go/budget-discovered")?,
        display_name: "Partial discovery budget fixture".into(),
        description: "Discovered output limit without a context window".into(),
        context_window_tokens: None,
        effective_context_window_percent: 95,
        auto_compact_token_limit: None,
        default_max_output_tokens: None,
        max_output_tokens_upper_limit: Some(8_192),
        default_verbosity: None,
        tool_output_truncation_estimated_tokens: None,
        capabilities: Default::default(),
        reasoning_effort_options: Vec::new(),
        source: ModelMetadataSource::RemoteDiscovered,
        endpoint: None,
    };
    let provider_id = ProviderId::parse("opencode-go")?;
    config.model_discovery_cache.providers.insert(
        holon::model_discovery::ModelDiscoveryCacheKey::new(
            provider_id.clone(),
            holon::config::ProviderEndpointId::default_endpoint(),
        ),
        ProviderModelDiscoveryCache {
            provider: provider_id,
            fetched_at: chrono::Utc::now(),
            source_url: Some(format!("http://{address}/v1/models")),
            response_hash: None,
            models: vec![discovered],
        },
    );

    // Use the real transport and tool dispatcher. No inference request can
    // leave loopback: the sole configured route has no fallback or credential.
    let host = RuntimeHost::new(config)?;
    host.create_public_named_agent_with_name(
        AGENT_ID,
        None,
        None,
        None,
        Some("Budget fixture"),
        AgentBootstrapExecution::Inline,
        true,
    )
    .await?;
    let runtime = host.get_public_agent(AGENT_ID).await?;
    wait_for_brief(&runtime, "budget initialization completed").await?;
    assert_unknown_budget(&runtime).await?;

    enqueue(&runtime, "run a subsequent turn").await?;
    wait_for_brief(&runtime, "budget later turn completed").await?;
    assert_unknown_budget(&runtime).await?;

    let known = runtime
        .set_model_override(
            ModelRouteRef::parse("opencode-go@default/budget-known")?,
            None,
        )
        .await?;
    assert_eq!(known.resolved_policy.context_window_tokens, Some(256_000));
    assert_eq!(
        known.resolved_policy.prompt_budget_estimated_tokens,
        243_200
    );
    enqueue(&runtime, "use the explicit known-context model").await?;
    wait_for_brief(&runtime, "budget known model completed").await?;

    runtime
        .set_model_override(
            ModelRouteRef::parse("opencode-go@default/budget-unknown")?,
            None,
        )
        .await?;
    assert_unknown_budget(&runtime).await?;
    enqueue(&runtime, "return to the unknown-context default").await?;
    wait_for_brief(&runtime, "budget unknown model completed").await?;

    runtime
        .set_model_override(
            ModelRouteRef::parse("opencode-go@default/budget-discovered")?,
            None,
        )
        .await?;
    assert_unknown_budget(&runtime).await?;
    enqueue(&runtime, "use partial discovered metadata").await?;
    wait_for_brief(&runtime, "budget discovered model completed").await?;

    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 6);
    let expected_models = [
        "budget-partial",
        "budget-partial",
        "budget-partial",
        "budget-known",
        "budget-unknown",
        "budget-discovered",
    ];
    for (request, expected_model) in requests.iter().zip(expected_models) {
        assert_eq!(request["model"], expected_model);
        assert_eq!(request["max_tokens"], 777);
    }
    let tool_result = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .context("real GetAgent tool result in continuation")?;
    assert_eq!(tool_result["tool_call_id"], "budget-get-agent");
    let tool_result: Value = serde_json::from_str(tool_result["content"].as_str().unwrap())?;
    assert_eq!(tool_result["status"], "success", "{tool_result}");
    assert_eq!(
        tool_result.pointer("/result/agent/model/effective_model"),
        Some(&json!(ModelRouteRef::parse(PARTIAL_MODEL)?)),
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

async fn exercise_truncated_chat_tool_batch() -> Result<()> {
    const PREVIOUS: &str = "prior-get-agent";
    const RETRIED: &str = "retry-list-work-items";
    const INITIALIZED: &str = "truncation fixture initialized";
    const COMPLETED: &str = "truncation fixture completed";
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                let index = {
                    let mut captured = captured.lock().unwrap();
                    let index = captured.len();
                    captured.push(body);
                    index
                };
                let call = |id, name, arguments| {
                    json!({
                        "id": id, "type": "function",
                        "function": {"name": name, "arguments": arguments}
                    })
                };
                let (message, finish_reason) = match index {
                    0 => (json!({"content": INITIALIZED}), "stop"),
                    1 => (
                        json!({"tool_calls": [call(PREVIOUS, "GetAgent", "{}")]}),
                        "tool_calls",
                    ),
                    2 => (
                        json!({"tool_calls": [
                            call("rejected-valid", "GetAgent", "{}"),
                            call("rejected-eof", "GetAgent", r#"{"agent_id":"unfinished"#)
                        ]}),
                        "length",
                    ),
                    3 => (
                        json!({"tool_calls": [call(RETRIED, "ListWorkItems", "{}")]}),
                        "tool_calls",
                    ),
                    4 => (json!({"content": COMPLETED}), "stop"),
                    _ => (json!({"content": "unexpected request"}), "stop"),
                };
                let mut message = message;
                message["role"] = json!("assistant");
                Json(json!({
                    "id": format!("truncation-response-{index}"),
                    "object": "chat.completion",
                    "created": 1,
                    "model": "loopback-budget-stub",
                    "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                }))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let home = std::path::PathBuf::from(std::env::var_os("HOLON_HOME").context("isolated home")?);
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": {"default": PARTIAL_MODEL},
            "runtime": {"disable_provider_fallback": true, "max_output_tokens": 777},
            "providers": {"opencode-go": {
                "transport": "openai_chat_completions",
                "base_url": format!("http://{address}/v1"),
                "auth": {"source": "none", "kind": "none"}
            }}
        }))?,
    )?;
    let host = RuntimeHost::new(AppConfig::load()?)?;
    host.create_public_named_agent_with_name(
        AGENT_ID,
        None,
        None,
        None,
        Some("Truncation fixture"),
        AgentBootstrapExecution::Inline,
        true,
    )
    .await?;
    let runtime = host.get_public_agent(AGENT_ID).await?;
    wait_for_brief(&runtime, INITIALIZED).await?;
    enqueue(&runtime, "exercise truncated tool arguments").await?;
    wait_for_brief(&runtime, COMPLETED).await?;

    // Bootstrap, prior tool round, two attempts for the truncated round, then
    // the continuation after the recovered tool. Only tool results from
    // committed calls are visible to the next model request.
    let requests = requests.lock().unwrap().clone();
    let expected_tool_history: [&[&str]; 5] =
        [&[], &[], &[PREVIOUS], &[PREVIOUS], &[PREVIOUS, RETRIED]];
    assert_eq!(requests.len(), expected_tool_history.len());
    for (request, expected_tool_ids) in requests.iter().zip(expected_tool_history) {
        assert_ne!(request["stream"], true);
        let tool_ids: Vec<_> = request["messages"]
            .as_array()
            .context("Chat Completions request messages")?
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["tool_call_id"].as_str().unwrap())
            .collect();
        assert_eq!(tool_ids, expected_tool_ids);
    }

    let history = runtime.recent_transcript(50).await?;
    let mut committed_calls: Vec<_> = history
        .iter()
        .filter_map(|entry| entry.data["blocks"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_use")
        .map(|block| block["id"].as_str().unwrap())
        .collect();
    committed_calls.sort_unstable();
    assert_eq!(committed_calls, [PREVIOUS, RETRIED]);

    let events = runtime.recent_events(100).await?;
    let mut executed_calls: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "tool_executed")
        .map(|event| {
            assert_eq!(event.data["status"], "success");
            (
                event.data["tool_call_id"].as_str().unwrap(),
                event.data["tool_name"].as_str().unwrap(),
            )
        })
        .collect();
    executed_calls.sort_unstable();
    assert_eq!(
        executed_calls,
        [(PREVIOUS, "GetAgent"), (RETRIED, "ListWorkItems")]
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

/// Regression for #5834: when llama.cpp `/apply-template` + `/tokenize`
/// reveals that an uncompacted continuation request would leave insufficient
/// headroom for `max_tokens=8192` inside a 65,536 window (simulating 60,855 /
/// 61,918 actual tokens vs ~51k local estimate), Holon must compact and
/// re-verify BEFORE sending to `/v1/chat/completions`, never sending the
/// overflowing request verbatim.
async fn exercise_llamacpp_pre_send_compaction() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SECRET_SENTINEL: &str = "SECRET_RAW_USER_PAYLOAD_DO_NOT_LOG_5834";
    const COMPLETED: &str = "compacted before headroom overflow";
    let chat_requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let chat_requests_srv = chat_requests.clone();
    let tokenize_calls = Arc::new(AtomicUsize::new(0));
    let tokenize_calls_srv = tokenize_calls.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new()
        .route(
            "/apply-template",
            post(|Json(body): Json<Value>| async move {
                let messages = body["messages"].as_array().cloned().unwrap_or_default();
                let compacted = messages.iter().any(|msg| {
                    msg["content"]
                        .as_str()
                        .is_some_and(|text| {
                            text.contains("Turn-local recap for older completed rounds")
                        })
                });
                let tool_msgs = messages
                    .iter()
                    .filter(|msg| msg["role"] == "tool")
                    .count();
                let marker = if compacted {
                    "COMPACTED"
                } else if tool_msgs >= 2 {
                    "UNCOMPACTED_LONG"
                } else {
                    "SHORT"
                };
                Json(json!({ "prompt": format!("<|im_start|>{marker}<|im_end|>") }))
            }),
        )
        .route(
            "/tokenize",
            post(move |Json(body): Json<Value>| {
                let calls = tokenize_calls_srv.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let content = body["content"].as_str().unwrap_or_default();
                    let count = if content.contains("UNCOMPACTED_LONG") {
                        // Exact incident #5834 turn 3623 input count:
                        // 60,855 + 8,192 = 69,047 > 65,536.
                        60_855
                    } else if content.contains("COMPACTED") {
                        // Fits comfortably after compaction: 32,000 + 8,192 = 40,192 <= 65,536.
                        32_000
                    } else {
                        6_400
                    };
                    Json(json!({ "tokens": vec![1u32; count] }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let captured = chat_requests_srv.clone();
                async move {
                    let index = {
                        let mut captured = captured.lock().unwrap();
                        let index = captured.len();
                        captured.push(body.clone());
                        index
                    };
                    let tool_msgs = body["messages"]
                        .as_array()
                        .map(|msgs| msgs.iter().filter(|m| m["role"] == "tool").count())
                        .unwrap_or(0);
                    let compacted = body["messages"].as_array().is_some_and(|msgs| {
                        msgs.iter().any(|msg| {
                            msg["content"]
                                .as_str()
                                .is_some_and(|text| {
                            text.contains("Turn-local recap for older completed rounds")
                        })
                        })
                    });
                    // Must NEVER receive the uncompacted 2-tool-round request verbatim.
                    assert!(
                        !(tool_msgs >= 2 && !compacted),
                        "over-headroom uncompacted request was sent verbatim to /v1/chat/completions"
                    );
                    let call = |id, name, arguments| {
                        json!({
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": arguments}
                        })
                    };
                    let (message, finish_reason, prompt_tokens) = match index {
                        0 => (json!({"role": "assistant", "content": "init ok"}), "stop", 6_400),
                        1 => (
                            json!({"role": "assistant", "content": null, "tool_calls": [call("c1", "GetAgent", "{}")]}),
                            "tool_calls",
                            6_400,
                        ),
                        2 => (
                            json!({"role": "assistant", "content": null, "tool_calls": [call("c2", "ListWorkItems", "{}")]}),
                            "tool_calls",
                            6_400,
                        ),
                        3 => (json!({"role": "assistant", "content": COMPLETED}), "stop", 32_000),
                        _ => (json!({"role": "assistant", "content": "unexpected"}), "stop", 6_400),
                    };
                    Json(json!({
                        "id": format!("llama-5834-{index}"),
                        "object": "chat.completion",
                        "created": 1,
                        "model": "qwen4-35b-a3b",
                        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
                        "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 128, "total_tokens": prompt_tokens + 128}
                    }))
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let home = std::path::PathBuf::from(std::env::var_os("HOLON_HOME").context("isolated home")?);
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": {"default": "llamacpp@default/qwen4-35b-a3b"},
            "models": {"catalog": {
                "llamacpp/qwen4-35b-a3b": {
                    "context_window_tokens": 65_536,
                    "runtime_max_output_tokens": 8_192
                }
            }},
            "runtime": {"disable_provider_fallback": true, "max_output_tokens": 8_192},
            "providers": {"llamacpp": {
                "transport": "openai_chat_completions",
                "base_url": format!("http://{address}/v1"),
                "auth": {"source": "none", "kind": "none"}
            }}
        }))?,
    )?;

    let host = RuntimeHost::new(AppConfig::load()?)?;
    host.create_public_named_agent_with_name(
        AGENT_ID,
        None,
        None,
        None,
        Some("LlamaCpp 5834 compaction fixture"),
        AgentBootstrapExecution::Inline,
        true,
    )
    .await?;
    let runtime = host.get_public_agent(AGENT_ID).await?;
    wait_for_brief(&runtime, "init ok").await?;
    enqueue(
        &runtime,
        &format!("run multi-round check {SECRET_SENTINEL}"),
    )
    .await?;
    wait_for_brief(&runtime, COMPLETED).await?;

    assert!(
        tokenize_calls.load(Ordering::SeqCst) >= 2,
        "expected /tokenize calls before and after pre-send compaction"
    );
    let sent = chat_requests.lock().unwrap().clone();
    assert_eq!(sent.len(), 4);

    let events = runtime.recent_events(100).await?;
    let compaction_event = events
        .iter()
        .find(|event| event.kind == "turn_local_compaction_applied")
        .context("expected turn_local_compaction_applied event")?;
    assert_eq!(compaction_event.data["cut_advanced"], true);

    let compacted_finished = events
        .iter()
        .find(|event| {
            event.kind == "provider_request_finished"
                && event.data["request_input_budget"]["pre_send_decision"]
                    == "compacted_and_allowed"
        })
        .context("expected provider_request_finished with compacted_and_allowed")?;
    let budget = &compacted_finished.data["request_input_budget"];
    assert_eq!(budget["pre_send_initial_effective_input_tokens"], 60_855);
    assert_eq!(budget["provider_counted_input_tokens"], 32_000);
    assert_eq!(budget["provider_count_source"], "llamacpp_tokenize");
    assert_eq!(budget["actual_input_tokens"], 32_000);
    assert_eq!(budget["estimation_delta_tokens"], 0);
    assert_eq!(budget["compaction_applied"], true);
    assert!(
        !budget.to_string().contains(SECRET_SENTINEL),
        "budget diagnostics must never contain raw message content"
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

/// Regression for #5834 turn 3624 (61,918 actual tokens vs 65,536 window,
/// max_tokens=8192): when compaction/reprojection cannot bring input +
/// max_tokens within the window, Holon blocks BEFORE sending to
/// `/v1/chat/completions` and emits content-free diagnostics.
async fn exercise_llamacpp_pre_send_budget_block() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SECRET_SENTINEL: &str = "SECRET_BLOCKED_PROMPT_5834";
    let chat_hits_after_init = Arc::new(AtomicUsize::new(0));
    let chat_hits_srv = chat_hits_after_init.clone();
    let initialized = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let initialized_template = initialized.clone();
    let initialized_chat = initialized.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new()
        .route(
            "/apply-template",
            post(move |Json(_body): Json<Value>| {
                let initialized = initialized_template.clone();
                async move {
                    let marker = if initialized.load(Ordering::SeqCst) {
                        "IRREDUCIBLE_3624"
                    } else {
                        "INIT"
                    };
                    Json(json!({ "prompt": marker }))
                }
            }),
        )
        .route(
            "/tokenize",
            post(|Json(body): Json<Value>| async move {
                let count = if body["content"].as_str() == Some("IRREDUCIBLE_3624") {
                    61_918
                } else {
                    4_000
                };
                Json(json!({ "tokens": vec![1u32; count] }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(_body): Json<Value>| {
                let initialized = initialized_chat.clone();
                let hits = chat_hits_srv.clone();
                async move {
                    if initialized.load(Ordering::SeqCst) {
                        hits.fetch_add(1, Ordering::SeqCst);
                    }
                    Json(json!({
                        "id": "llama-5834-init",
                        "object": "chat.completion",
                        "created": 1,
                        "model": "qwen4-35b-a3b",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "init ok"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 4_000, "completion_tokens": 32, "total_tokens": 4_032}
                    }))
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let home = std::path::PathBuf::from(std::env::var_os("HOLON_HOME").context("isolated home")?);
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": {"default": "llamacpp@default/qwen4-35b-a3b"},
            "models": {"catalog": {
                "llamacpp/qwen4-35b-a3b": {
                    "context_window_tokens": 65_536,
                    "runtime_max_output_tokens": 8_192
                }
            }},
            "runtime": {"disable_provider_fallback": true, "max_output_tokens": 8_192},
            "providers": {"llamacpp": {
                "transport": "openai_chat_completions",
                "base_url": format!("http://{address}/v1"),
                "auth": {"source": "none", "kind": "none"}
            }}
        }))?,
    )?;

    let host = RuntimeHost::new(AppConfig::load()?)?;
    host.create_public_named_agent_with_name(
        AGENT_ID,
        None,
        None,
        None,
        Some("LlamaCpp 5834 block fixture"),
        AgentBootstrapExecution::Inline,
        true,
    )
    .await?;
    let runtime = host.get_public_agent(AGENT_ID).await?;
    wait_for_brief(&runtime, "init ok").await?;
    initialized.store(true, Ordering::SeqCst);

    enqueue(&runtime, &format!("irreducible prompt {SECRET_SENTINEL}")).await?;
    wait_for_brief(&runtime, "remaining output headroom was insufficient").await?;

    assert_eq!(
        chat_hits_after_init.load(Ordering::SeqCst),
        0,
        "irreducible over-headroom request must never be sent to /v1/chat/completions"
    );

    let events = runtime.recent_events(100).await?;
    let blocked = events
        .iter()
        .find(|event| event.kind == "turn_local_pre_send_budget_blocked")
        .context("expected turn_local_pre_send_budget_blocked event")?;
    let budget = &blocked.data["request_input_budget"];
    assert_eq!(budget["provider_counted_input_tokens"], 61_918);
    assert_eq!(budget["context_window_tokens"], 65_536);
    assert_eq!(budget["requested_output_tokens"], 8_192);
    assert_eq!(budget["available_output_tokens"], 3_618);
    assert_eq!(budget["output_headroom_deficit_tokens"], 4_574);
    assert_eq!(
        budget["pre_send_decision"],
        "blocked_insufficient_output_headroom"
    );
    assert!(
        !blocked.data.to_string().contains(SECRET_SENTINEL),
        "blocked audit event must never contain raw message content"
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

/// Control test for #5834: when `/apply-template` is unavailable (404), Holon
/// falls back to the conservative local estimator and short requests complete
/// cleanly without triggering unnecessary compaction.
async fn exercise_llamacpp_fallback_short_request_control() -> Result<()> {
    use axum::http::StatusCode;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const COMPLETED: &str = "short request completed without compaction";
    let template_hits = Arc::new(AtomicUsize::new(0));
    let template_hits_srv = template_hits.clone();
    let chat_hits = Arc::new(AtomicUsize::new(0));
    let chat_hits_srv = chat_hits.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new()
        .route(
            "/apply-template",
            post(move || {
                let hits = template_hits_srv.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NOT_FOUND
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(_body): Json<Value>| {
                let hits = chat_hits_srv.clone();
                async move {
                    let index = hits.fetch_add(1, Ordering::SeqCst);
                    let text = if index == 0 { "init ok" } else { COMPLETED };
                    Json(json!({
                        "id": format!("llama-fallback-{index}"),
                        "object": "chat.completion",
                        "created": 1,
                        "model": "qwen4-35b-a3b",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 5_000, "completion_tokens": 24, "total_tokens": 5_024}
                    }))
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let home = std::path::PathBuf::from(std::env::var_os("HOLON_HOME").context("isolated home")?);
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": {"default": "llamacpp@default/qwen4-35b-a3b"},
            "models": {"catalog": {
                "llamacpp/qwen4-35b-a3b": {
                    "context_window_tokens": 65_536,
                    "runtime_max_output_tokens": 8_192
                }
            }},
            "runtime": {"disable_provider_fallback": true, "max_output_tokens": 8_192},
            "providers": {"llamacpp": {
                "transport": "openai_chat_completions",
                "base_url": format!("http://{address}/v1"),
                "auth": {"source": "none", "kind": "none"}
            }}
        }))?,
    )?;

    let host = RuntimeHost::new(AppConfig::load()?)?;
    host.create_public_named_agent_with_name(
        AGENT_ID,
        None,
        None,
        None,
        Some("LlamaCpp 5834 fallback fixture"),
        AgentBootstrapExecution::Inline,
        true,
    )
    .await?;
    let runtime = host.get_public_agent(AGENT_ID).await?;
    wait_for_brief(&runtime, "init ok").await?;
    enqueue(&runtime, "short control prompt").await?;
    wait_for_brief(&runtime, COMPLETED).await?;

    assert_eq!(chat_hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        template_hits.load(Ordering::SeqCst),
        1,
        "unsupported /apply-template should be negative-cached after the first 404"
    );
    let events = runtime.recent_events(100).await?;
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "turn_local_compaction_applied"),
        "short request must not trigger unnecessary compaction"
    );
    let finished = events
        .iter()
        .rev()
        .find(|event| event.kind == "provider_request_finished")
        .context("expected provider_request_finished")?;
    let budget = &finished.data["request_input_budget"];
    assert_eq!(budget["provider_counted_input_tokens"], Value::Null);
    assert_eq!(
        budget["provider_count_fallback_reason"],
        "endpoint_unsupported"
    );
    assert_eq!(budget["pre_send_decision"], "allowed");
    assert_eq!(budget["compaction_applied"], false);
    assert_eq!(budget["actual_input_tokens"], 5_000);

    host.shutdown().await?;
    server.abort();
    Ok(())
}

async fn assert_unknown_budget(runtime: &RuntimeHandle) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let summary = loop {
        match runtime.agent_summary().await {
            Ok(summary) => break summary,
            Err(error)
                if error.is::<holon::runtime_db::RuntimeDbRetryableError>()
                    && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => return Err(error),
        }
    };
    let policy = &summary.model.resolved_policy;
    assert_eq!(policy.context_window_tokens, None);
    assert_eq!(policy.prompt_budget_estimated_tokens, 128_000);
    assert_eq!(policy.compaction_trigger_estimated_tokens, 108_800);
    assert_eq!(policy.compaction_keep_recent_estimated_tokens, 41_344);
    assert_eq!(
        policy
            .evidence
            .source_for(ModelMetadataField::PromptBudgetEstimatedTokens),
        Some(ModelMetadataOrigin::RuntimeDefault),
    );
    Ok(())
}

async fn enqueue(runtime: &RuntimeHandle, text: &str) -> Result<()> {
    runtime
        .enqueue(MessageEnvelope::new(
            AGENT_ID,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        ))
        .await?;
    Ok(())
}

async fn wait_for_brief(runtime: &RuntimeHandle, text: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if runtime
            .recent_briefs(20)
            .await?
            .iter()
            .any(|brief| brief.text.contains(text))
            && runtime.agent_state().await?.current_run_id.is_none()
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "missing final regression result: {text}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
