//! Real HTTP phase boundaries; task-local budgets never mutate process env.

use super::support::*;
use super::*;
use crate::provider::{
    provider_transport_diagnostics,
    retry::{classify_provider_error, ProviderFailureKind},
    transports::{HttpTimeouts, HTTP_TIMEOUTS_OVERRIDE},
};
use std::time::Duration;

fn budgets() -> HttpTimeouts {
    HttpTimeouts {
        connect: Duration::from_millis(100),
        request: Duration::from_millis(500),
        text_headers: Duration::from_millis(100),
        body: Duration::from_millis(300),
        idle: Duration::from_millis(300),
        total: None,
    }
}

#[derive(Clone, Copy, Debug)]
enum Transport {
    Anthropic,
    Codex,
}

impl Transport {
    fn provider(self, url: &str) -> (ProviderFixture, Box<dyn AgentProvider>) {
        match self {
            Self::Anthropic => {
                let mut fixture = ProviderFixture::anthropic("test");
                fixture.config.base_url = url.into();
                let provider = AnthropicProvider::from_runtime_config(
                    &fixture.config,
                    "claude-sonnet-4-5",
                    1024,
                    fixture.home.path(),
                    true,
                    TEST_CLIENT_VERSION,
                )
                .unwrap();
                (fixture, Box::new(provider))
            }
            Self::Codex => {
                let mut fixture = ProviderFixture::codex();
                fixture.config.base_url = url.into();
                let provider = codex_provider(&fixture, 2048);
                (fixture, Box::new(provider))
            }
        }
    }

    fn terminal(self) -> String {
        match self {
            Self::Anthropic => concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":",
                "{\"id\":\"msg_test\",\"type\":\"message\",\"role\":\"assistant\",",
                "\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",",
                "\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",",
                "\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",",
                "\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            )
            .to_string(),
            Self::Codex => format!(
                "event: response.completed\ndata: {}\n\n",
                serde_json::json!({
                    "type": "response.completed",
                    "response": {"id":"resp_test","status":"completed","output":[{
                        "type":"message","role":"assistant","content":[{
                            "type":"output_text","text":"ok"
                        }]
                    }]}
                })
            ),
        }
    }
}

const SSE_HEADERS: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";

fn chunk(bytes: &[u8]) -> Vec<u8> {
    [format!("{:x}\r\n", bytes.len()).as_bytes(), bytes, b"\r\n"].concat()
}

fn assert_timeout(error: &anyhow::Error, stage: &str) {
    let diagnostics = provider_transport_diagnostics(error).expect("transport diagnostics");
    assert_eq!(diagnostics.stage, stage, "{error:#}");
    assert_eq!(
        classify_provider_error(error).kind,
        ProviderFailureKind::Timeout,
        "{error:#}"
    );
}

#[tokio::test]
async fn phase_timeout_text_senders_bound_missing_headers() {
    for transport in [Transport::Anthropic, Transport::Codex] {
        HTTP_TIMEOUTS_OVERRIDE
            .scope(budgets(), async {
                // TCP is accepted and the request drained: this is NOT a connect timeout.
                let url = spawn_raw_http_server_scripted(vec![vec![(800, vec![])]]).await;
                let (_fixture, provider) = transport.provider(&url);
                let error = tokio::time::timeout(
                    Duration::from_millis(350),
                    provider.complete_turn(provider_turn_request()),
                )
                .await
                .expect("text headers deadline must precede the old request deadline")
                .unwrap_err();
                assert_timeout(
                    &error,
                    match transport {
                        Transport::Anthropic => "request_send",
                        Transport::Codex => "streaming_request_send",
                    },
                );
            })
            .await;
    }
}

#[tokio::test]
async fn phase_timeout_continuous_stream_outlives_default_request_budget() {
    for transport in [Transport::Anthropic, Transport::Codex] {
        HTTP_TIMEOUTS_OVERRIDE
            .scope(budgets(), async {
                let mut script = vec![(0, SSE_HEADERS.to_vec())];
                for _ in 0..7 {
                    script.push((100, chunk(b": ping\n\n")));
                }
                script.push((0, chunk(transport.terminal().as_bytes())));
                script.push((0, b"0\r\n\r\n".to_vec()));
                let url = spawn_raw_http_server_scripted(vec![script]).await;
                let (_fixture, provider) = transport.provider(&url);
                let response = provider
                    .complete_turn(provider_turn_request())
                    .await
                    .expect("progressing SSE must not inherit a default total deadline");
                assert!(
                    matches!(&response.blocks[0], ModelBlock::Text { text } if text == "ok"),
                    "{transport:?}: {:?}",
                    response.blocks
                );
            })
            .await;
    }
}

#[tokio::test]
async fn phase_timeout_first_body_and_stalled_stream_use_idle_deadline() {
    for transport in [Transport::Anthropic, Transport::Codex] {
        for initial_chunk in [false, true] {
            HTTP_TIMEOUTS_OVERRIDE
                .scope(budgets(), async {
                    let mut script = vec![(0, SSE_HEADERS.to_vec())];
                    if initial_chunk {
                        script.push((0, chunk(b": ping\n\n")));
                    }
                    script.push((800, vec![]));
                    let url = spawn_raw_http_server_scripted(vec![script]).await;
                    let (_fixture, provider) = transport.provider(&url);
                    let error = provider
                        .complete_turn(provider_turn_request())
                        .await
                        .unwrap_err();
                    assert_timeout(&error, "streaming_response_body");
                })
                .await;
        }
    }
}

#[tokio::test]
async fn phase_timeout_json_and_error_bodies_keep_independent_budget() {
    for transport in [Transport::Anthropic, Transport::Codex] {
        for status in ["200 OK", "503 Service Unavailable"] {
            HTTP_TIMEOUTS_OVERRIDE
                .scope(budgets(), async {
                    let headers = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: 1024\r\nconnection: close\r\n\r\n"
                    );
                    let url = spawn_raw_http_server_scripted(vec![vec![
                        (0, headers.into_bytes()),
                        (800, vec![]),
                    ]])
                    .await;
                    let (_fixture, provider) = transport.provider(&url);
                    let error = tokio::time::timeout(
                        Duration::from_millis(650),
                        provider.complete_turn(provider_turn_request()),
                    )
                    .await
                    .expect("body reader must stop at its own budget")
                    .unwrap_err();
                    if status.starts_with("503") {
                        // Preserve status-based retries even if its body cannot be read.
                        let diagnostics = provider_transport_diagnostics(&error).unwrap();
                        assert_eq!(diagnostics.stage, "response_status");
                        assert_eq!(diagnostics.status, Some(503));
                    } else {
                        assert_timeout(
                            &error,
                            match transport {
                                Transport::Anthropic => "response_body",
                                Transport::Codex => "streaming_response_body",
                            },
                        );
                    }
                })
                .await;
        }
    }
}

#[tokio::test]
async fn phase_timeout_cancelling_request_drops_connection_without_retry() {
    use tokio::{io::AsyncReadExt, net::TcpListener, sync::oneshot};
    for transport in [Transport::Anthropic, Transport::Codex] {
        HTTP_TIMEOUTS_OVERRIDE.scope(budgets(), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (accepted_tx, accepted_rx) = oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 4096];
                assert!(stream.read(&mut bytes).await.unwrap() > 0);
                accepted_tx.send(()).unwrap();
                while stream.read(&mut bytes).await.unwrap() > 0 {}
                assert!(
                    tokio::time::timeout(Duration::from_millis(150), listener.accept())
                        .await.is_err(),
                    "cancellation must not spawn another attempt"
                );
            });
            let (_fixture, direct_provider) = transport.provider(&url);
            let (provider_name, model) = match transport {
                Transport::Anthropic => ("anthropic", "claude-sonnet-4-5"),
                Transport::Codex => ("openai-codex", "gpt-5.4"),
            };
            let provider = single_route(provider_name, model, direct_provider.into());
            let mut call = Box::pin(provider.complete_turn(provider_turn_request()));
            tokio::select! {
                accepted = accepted_rx => accepted.unwrap(),
                response = &mut call => panic!("unexpected response before cancellation: {response:?}"),
            }
            drop(call);
            tokio::time::timeout(Duration::from_secs(1), server)
                .await.expect("cancelled request must close its connection")
                .unwrap();
        }).await;
    }
}

#[tokio::test]
async fn phase_timeout_explicit_legacy_total_still_caps_progressing_stream() {
    let mut timeouts = budgets();
    timeouts.total = Some(Duration::from_millis(200));
    for transport in [Transport::Anthropic, Transport::Codex] {
        HTTP_TIMEOUTS_OVERRIDE
            .scope(timeouts, async {
                let mut script = vec![(0, SSE_HEADERS.to_vec())];
                for _ in 0..7 {
                    script.push((50, chunk(b": ping\n\n")));
                }
                let url = spawn_raw_http_server_scripted(vec![script]).await;
                let (_fixture, provider) = transport.provider(&url);
                let error = provider
                    .complete_turn(provider_turn_request())
                    .await
                    .unwrap_err();
                assert_timeout(&error, "streaming_response_body");
            })
            .await;
    }
}

fn anthropic_route_fixture(
    provider_id: &str,
    endpoint_id: &str,
    url: &str,
    timeouts: crate::config::ProviderTimeoutsConfig,
) -> ProviderFixture {
    let mut fixture = ProviderFixture::anthropic("test-key");
    let pid = crate::config::ProviderId::parse(provider_id).unwrap();
    fixture.config.id = pid.clone();
    fixture.config.route_provider = pid;
    fixture.config.route_endpoint = crate::config::ProviderEndpointId::parse(endpoint_id).unwrap();
    fixture.config.base_url = url.into();
    fixture.config.timeouts = timeouts;
    fixture
}

struct ScriptedHttpServer {
    url: String,
    accept_task: tokio::task::JoinHandle<()>,
    connection_tasks: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Drop for ScriptedHttpServer {
    fn drop(&mut self) {
        self.accept_task.abort();
        if let Ok(mut tasks) = self.connection_tasks.lock() {
            for task in tasks.drain(..) {
                task.abort();
            }
        }
    }
}

async fn drain_request_bytes(stream: &mut tokio::net::TcpStream) -> bool {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 4096];
    let mut req = Vec::new();
    loop {
        let Ok(n) = stream.read(&mut buf).await else {
            return false;
        };
        if n == 0 {
            return false;
        }
        req.extend_from_slice(&buf[..n]);
        if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
            let header_str = String::from_utf8_lossy(&req[..pos]);
            let content_len = header_str
                .lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| val.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if req.len() >= pos + 4 + content_len {
                return true;
            }
        }
    }
}

/// Spawn a local HTTP server that accepts `expected_concurrent` connections,
/// drains each HTTP request completely, invokes `on_ready` once all expected
/// requests are in-flight (ideal for pausing Tokio's virtual clock after real
/// loopback TCP I/O completes), then executes the response script.
async fn spawn_controlled_clock_http_server(
    expected_concurrent: usize,
    script: Vec<(Duration, Vec<u8>)>,
    stall_after_script: bool,
) -> ScriptedHttpServer {
    use tokio::{io::AsyncWriteExt, net::TcpListener, sync::Barrier};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let script = std::sync::Arc::new(script);
    let barrier = std::sync::Arc::new(Barrier::new(expected_concurrent.max(1)));
    let connection_tasks = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let tasks_ref = std::sync::Arc::clone(&connection_tasks);
    let accept_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let script = std::sync::Arc::clone(&script);
            let barrier = std::sync::Arc::clone(&barrier);
            let handle = tokio::spawn(async move {
                if !drain_request_bytes(&mut stream).await {
                    return;
                }
                let leader = barrier.wait().await.is_leader();
                for (delay, bytes) in script.iter() {
                    if !delay.is_zero() {
                        // Let loopback TCP reads settle before pausing so Tokio's
                        // timing-wheel cascade cannot advance past real socket I/O.
                        if leader {
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            tokio::time::pause();
                        }
                        tokio::time::sleep(*delay).await;
                        if leader {
                            tokio::time::resume();
                        }
                    }
                    if !bytes.is_empty() && stream.write_all(bytes).await.is_err() {
                        return;
                    }
                }
                if stall_after_script {
                    if leader {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        tokio::time::pause();
                    }
                    std::future::pending::<()>().await;
                }
            });
            if let Ok(mut guard) = tasks_ref.lock() {
                guard.push(handle);
            }
        }
    });
    ScriptedHttpServer {
        url: format!("http://{addr}"),
        accept_task,
        connection_tasks,
    }
}

fn ensure_clock_resumed() {
    // `tokio::time::resume()` panics if the clock is not paused; ignore via
    // checking whether a test left it paused is avoided by catching unwind.
    let _ = std::panic::catch_unwind(tokio::time::resume);
}

fn read_trace_timeout_policies(home: &std::path::Path) -> Vec<serde_json::Value> {
    let root = home.join(".holon").join("http-trace");
    let mut files = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)
            .unwrap_or_else(|err| panic!("failed to read trace dir {}: {err}", dir.display()))
        {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut policies = Vec::new();
    for file in files {
        let content = std::fs::read_to_string(&file).unwrap();
        for line in content.lines() {
            if let Ok(event) = serde_json::from_str::<serde_json::Value>(line) {
                if event["type"] == "timeout_policy" {
                    policies.push(event["policy"].clone());
                }
            }
        }
    }
    policies
}

#[tokio::test]
async fn controlled_clock_235s_delayed_headers_timeout_cloud_and_custom_at_90s_but_llamacpp_succeeds(
) {
    use crate::provider::http_trace::ProviderHttpTrace;
    use crate::provider::transports::{HttpTimeoutEnv, HTTP_TIMEOUT_ENV_OVERRIDE};

    let make_delayed_server = || {
        let terminal = Transport::Anthropic.terminal();
        spawn_controlled_clock_http_server(
            1,
            vec![
                (Duration::from_secs(235), SSE_HEADERS.to_vec()),
                (Duration::ZERO, chunk(terminal.as_bytes())),
                (Duration::ZERO, b"0\r\n\r\n".to_vec()),
            ],
            false,
        )
    };

    // Empty env override isolates this test from host process env vars.
    HTTP_TIMEOUT_ENV_OVERRIDE
        .scope(HttpTimeoutEnv::default(), async {
            // Same-protocol cloud provider (anthropic) times out at 90s.
            let cloud_server = make_delayed_server().await;
            let cloud_fixture = anthropic_route_fixture(
                "anthropic",
                "default",
                &cloud_server.url,
                Default::default(),
            );
            let cloud = AnthropicProvider::from_runtime_config(
                &cloud_fixture.config,
                "claude-sonnet-4-6",
                1024,
                cloud_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap()
            .with_http_trace_for_tests(ProviderHttpTrace::all_for_tests(cloud_fixture.home.path()));
            let cloud_start = tokio::time::Instant::now();
            let cloud_err = cloud
                .complete_turn(provider_turn_request())
                .await
                .unwrap_err();
            let cloud_elapsed = cloud_start.elapsed();
            drop(cloud_server);
            ensure_clock_resumed();
            assert_timeout(&cloud_err, "request_send");
            assert!(
                cloud_elapsed >= Duration::from_secs(90) && cloud_elapsed < Duration::from_secs(95),
                "expected cloud timeout at ~90s, got {cloud_elapsed:?}"
            );
            let cloud_policies = read_trace_timeout_policies(cloud_fixture.home.path());
            assert_eq!(cloud_policies.len(), 1);
            assert_eq!(cloud_policies[0]["response_headers_timeout_ms"], 90_000);
            assert!(cloud_policies[0]["total_timeout_ms"].is_null());

            // Custom provider on loopback URL (not llamacpp) also times out at 90s (no URL guessing).
            let custom_server = make_delayed_server().await;
            let custom_fixture = anthropic_route_fixture(
                "custom-local",
                "default",
                &custom_server.url,
                Default::default(),
            );
            let custom = AnthropicProvider::from_runtime_config(
                &custom_fixture.config,
                "local-model",
                1024,
                custom_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap();
            let custom_start = tokio::time::Instant::now();
            let custom_err = custom
                .complete_turn(provider_turn_request())
                .await
                .unwrap_err();
            let custom_elapsed = custom_start.elapsed();
            drop(custom_server);
            ensure_clock_resumed();
            assert_timeout(&custom_err, "request_send");
            assert!(
                custom_elapsed >= Duration::from_secs(90)
                    && custom_elapsed < Duration::from_secs(95),
                "custom loopback provider must retain 90s headers budget, got {custom_elapsed:?}"
            );

            // Built-in llamacpp (600s text_headers default, no env or file overrides) succeeds at 235s.
            let llama_server = make_delayed_server().await;
            let llama_fixture = anthropic_route_fixture(
                "llamacpp",
                "default",
                &llama_server.url,
                Default::default(),
            );
            let llama = AnthropicProvider::from_runtime_config(
                &llama_fixture.config,
                "qwen4-35b",
                1024,
                llama_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap()
            .with_http_trace_for_tests(ProviderHttpTrace::all_for_tests(llama_fixture.home.path()));
            let llama_start = tokio::time::Instant::now();
            let response = llama
                .complete_turn(provider_turn_request())
                .await
                .expect("built-in llamacpp 600s headers budget must succeed for 235s delay");
            let llama_elapsed = llama_start.elapsed();
            drop(llama_server);
            ensure_clock_resumed();
            assert!(
                llama_elapsed >= Duration::from_secs(235)
                    && llama_elapsed < Duration::from_secs(240),
                "expected llamacpp completion at ~235s, got {llama_elapsed:?}"
            );
            assert!(matches!(&response.blocks[0], ModelBlock::Text { text } if text == "ok"));
            let llama_policies = read_trace_timeout_policies(llama_fixture.home.path());
            assert_eq!(llama_policies.len(), 1);
            assert_eq!(llama_policies[0]["response_headers_timeout_ms"], 600_000);
            assert_eq!(llama_policies[0]["stream_idle_timeout_ms"], 300_000);
            assert!(llama_policies[0]["total_timeout_ms"].is_null());
        })
        .await;
}

#[tokio::test]
async fn controlled_clock_early_headers_late_first_chunk_uses_idle_not_text_headers() {
    use crate::provider::transports::{HttpTimeoutEnv, HTTP_TIMEOUT_ENV_OVERRIDE};

    // Headers arrive immediately; first chunk stalls -> must hit 300s idle,
    // NOT 600s llamacpp text_headers.
    let server =
        spawn_controlled_clock_http_server(1, vec![(Duration::ZERO, SSE_HEADERS.to_vec())], true)
            .await;

    HTTP_TIMEOUT_ENV_OVERRIDE
        .scope(HttpTimeoutEnv::default(), async {
            let llama_fixture =
                anthropic_route_fixture("llamacpp", "default", &server.url, Default::default());
            let llama = AnthropicProvider::from_runtime_config(
                &llama_fixture.config,
                "qwen4-35b",
                1024,
                llama_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap();
            let start = tokio::time::Instant::now();
            let err = llama
                .complete_turn(provider_turn_request())
                .await
                .unwrap_err();
            let elapsed = start.elapsed();
            drop(server);
            ensure_clock_resumed();
            assert_timeout(&err, "streaming_response_body");
            assert!(
                elapsed >= Duration::from_secs(300) && elapsed < Duration::from_secs(305),
                "late first chunk must time out at 300s idle, got {elapsed:?}"
            );
        })
        .await;
}

#[tokio::test]
async fn controlled_clock_progressing_stream_over_300s_succeeds_by_default_and_caps_with_explicit_total(
) {
    use crate::provider::transports::{HttpTimeoutEnv, HTTP_TIMEOUT_ENV_OVERRIDE};

    let make_stream_server = || {
        // 10 chunks spaced 40s apart = 400s total (> 300s), each gap < 300s idle.
        let mut script = vec![(Duration::ZERO, SSE_HEADERS.to_vec())];
        for _ in 0..10 {
            script.push((Duration::from_secs(40), chunk(b": ping\n\n")));
        }
        script.push((
            Duration::ZERO,
            chunk(Transport::Anthropic.terminal().as_bytes()),
        ));
        script.push((Duration::ZERO, b"0\r\n\r\n".to_vec()));
        spawn_controlled_clock_http_server(1, script, false)
    };

    HTTP_TIMEOUT_ENV_OVERRIDE
        .scope(HttpTimeoutEnv::default(), async {
            // Default llamacpp has no total cap -> completes after 400s virtual time.
            let default_server = make_stream_server().await;
            let default_fixture = anthropic_route_fixture(
                "llamacpp",
                "default",
                &default_server.url,
                Default::default(),
            );
            let default_llama = AnthropicProvider::from_runtime_config(
                &default_fixture.config,
                "qwen4-35b",
                1024,
                default_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap();
            let start = tokio::time::Instant::now();
            let response = default_llama
                .complete_turn(provider_turn_request())
                .await
                .expect("progressing stream > 300s must not be truncated when total is unset");
            let elapsed = start.elapsed();
            drop(default_server);
            ensure_clock_resumed();
            assert!(
                elapsed >= Duration::from_secs(400) && elapsed < Duration::from_secs(410),
                "expected progressing stream to finish at ~400s, got {elapsed:?}"
            );
            assert!(matches!(&response.blocks[0], ModelBlock::Text { text } if text == "ok"));

            // Explicit total_secs=250 truncates the progressing stream at 250s.
            let capped_server = make_stream_server().await;
            let capped_fixture = anthropic_route_fixture(
                "llamacpp",
                "default",
                &capped_server.url,
                crate::config::ProviderTimeoutsConfig {
                    total_secs: Some(250),
                    ..Default::default()
                },
            );
            let capped_llama = AnthropicProvider::from_runtime_config(
                &capped_fixture.config,
                "qwen4-35b",
                1024,
                capped_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap();
            let cap_start = tokio::time::Instant::now();
            let err = capped_llama
                .complete_turn(provider_turn_request())
                .await
                .unwrap_err();
            let cap_elapsed = cap_start.elapsed();
            drop(capped_server);
            ensure_clock_resumed();
            assert_timeout(&err, "streaming_response_body");
            assert!(
                cap_elapsed >= Duration::from_secs(250) && cap_elapsed < Duration::from_secs(255),
                "explicit total_secs=250 must truncate stream at ~250s, got {cap_elapsed:?}"
            );
        })
        .await;
}

#[tokio::test]
async fn controlled_clock_full_request_enforces_min_of_request_and_explicit_total() {
    use crate::provider::transports::{HttpTimeoutEnv, HTTP_TIMEOUT_ENV_OVERRIDE};

    let json_body = serde_json::json!({
        "id": "resp_ok",
        "status": "completed",
        "output": [{
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "ok"}]
        }]
    })
    .to_string();
    let response_bytes = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        json_body.len(),
        json_body
    )
    .into_bytes();

    HTTP_TIMEOUT_ENV_OVERRIDE
        .scope(HttpTimeoutEnv::default(), async {
            for (request_secs, total_secs) in [(300, Some(50)), (50, Some(300))] {
                let server = spawn_controlled_clock_http_server(
                    1,
                    vec![(Duration::from_secs(100), response_bytes.clone())],
                    false,
                )
                .await;
                let mut fixture = ProviderFixture::openai("test-key");
                fixture.config.base_url = server.url.clone();
                fixture.config.timeouts = crate::config::ProviderTimeoutsConfig {
                    request_secs: Some(request_secs),
                    total_secs,
                    ..Default::default()
                };
                let provider = OpenAiProvider::from_runtime_config(
                    &fixture.config,
                    "gpt-5.4",
                    1024,
                    fixture.home.path(),
                    TEST_CLIENT_VERSION,
                )
                .unwrap();
                let start = tokio::time::Instant::now();
                let err = provider
                    .complete_turn(provider_turn_request())
                    .await
                    .unwrap_err();
                let elapsed = start.elapsed();
                drop(server);
                ensure_clock_resumed();
                assert_timeout(&err, "request_send");
                assert!(
                    elapsed >= Duration::from_secs(50) && elapsed < Duration::from_secs(55),
                    "FullRequest with request={request_secs}s total={total_secs:?} must cap at 50s, got {elapsed:?}"
                );
            }
        })
        .await;
}

#[tokio::test]
async fn concurrent_multi_provider_and_dual_endpoint_isolation_and_global_idle_env() {
    use crate::provider::http_trace::ProviderHttpTrace;
    use crate::provider::transports::{HttpTimeoutEnv, HTTP_TIMEOUT_ENV_OVERRIDE};

    let make_concurrent_delayed_150s = || {
        let terminal = Transport::Anthropic.terminal();
        // Accepts 2 concurrent requests, waits for both to drain, then delays 150s.
        spawn_controlled_clock_http_server(
            2,
            vec![
                (Duration::from_secs(150), SSE_HEADERS.to_vec()),
                (Duration::ZERO, chunk(terminal.as_bytes())),
                (Duration::ZERO, b"0\r\n\r\n".to_vec()),
            ],
            false,
        )
    };

    HTTP_TIMEOUT_ENV_OVERRIDE
        .scope(HttpTimeoutEnv::default(), async {
            // 1) Concurrent different providers in the same process: llamacpp vs anthropic.
            let server = make_concurrent_delayed_150s().await;
            let cloud_fixture =
                anthropic_route_fixture("anthropic", "default", &server.url, Default::default());
            let llama_fixture =
                anthropic_route_fixture("llamacpp", "default", &server.url, Default::default());
            let cloud = AnthropicProvider::from_runtime_config(
                &cloud_fixture.config,
                "claude-sonnet-4-6",
                1024,
                cloud_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap()
            .with_http_trace_for_tests(ProviderHttpTrace::all_for_tests(cloud_fixture.home.path()));
            let llama = AnthropicProvider::from_runtime_config(
                &llama_fixture.config,
                "qwen4-35b",
                1024,
                llama_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap()
            .with_http_trace_for_tests(ProviderHttpTrace::all_for_tests(llama_fixture.home.path()));

            let (cloud_res, llama_res) = tokio::join!(
                cloud.complete_turn(provider_turn_request()),
                llama.complete_turn(provider_turn_request()),
            );
            drop(server);
            ensure_clock_resumed();
            assert_timeout(&cloud_res.unwrap_err(), "request_send");
            assert!(
                llama_res.is_ok(),
                "llamacpp must succeed concurrently with cloud 90s timeout"
            );

            // 2) Concurrent dual endpoints of the same provider (llamacpp@default vs llamacpp@slow)
            //    with sparse override, inheritance, and repeated calls verifying client reuse isolation.
            let dual_server = make_concurrent_delayed_150s().await;
            let default_ep_fixture = anthropic_route_fixture(
                "llamacpp",
                "default",
                &dual_server.url,
                crate::config::ProviderTimeoutsConfig {
                    connect_secs: Some(15),
                    text_headers_secs: Some(100),
                    idle_ms: Some(600_000),
                    total_secs: Some(120),
                    ..Default::default()
                },
            );
            let slow_ep_fixture = anthropic_route_fixture(
                "llamacpp",
                "slow",
                &dual_server.url,
                crate::config::ProviderTimeoutsConfig {
                    connect_secs: Some(15),        // inherited from provider layer
                    text_headers_secs: Some(1200), // endpoint override
                    idle_ms: Some(600_000),        // inherited from provider layer
                    total_secs: None,              // no default-endpoint leak
                    ..Default::default()
                },
            );
            let default_ep = AnthropicProvider::from_runtime_config(
                &default_ep_fixture.config,
                "qwen4-35b",
                1024,
                default_ep_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap()
            .with_http_trace_for_tests(ProviderHttpTrace::all_for_tests(
                default_ep_fixture.home.path(),
            ));
            let slow_ep = AnthropicProvider::from_runtime_config(
                &slow_ep_fixture.config,
                "qwen4-35b",
                1024,
                slow_ep_fixture.home.path(),
                true,
                TEST_CLIENT_VERSION,
            )
            .unwrap()
            .with_http_trace_for_tests(ProviderHttpTrace::all_for_tests(
                slow_ep_fixture.home.path(),
            ));

            // Run two rounds to exercise client reuse on both endpoints without budget mixing.
            for _ in 0..2 {
                let (default_res, slow_res) = tokio::join!(
                    default_ep.complete_turn(provider_turn_request()),
                    slow_ep.complete_turn(provider_turn_request()),
                );
                ensure_clock_resumed();
                assert_timeout(&default_res.unwrap_err(), "request_send");
                assert!(
                    slow_res.is_ok(),
                    "llamacpp@slow must succeed while llamacpp@default fails"
                );
            }
            drop(dual_server);
            let default_policies = read_trace_timeout_policies(default_ep_fixture.home.path());
            let slow_policies = read_trace_timeout_policies(slow_ep_fixture.home.path());
            assert_eq!(default_policies.len(), 2);
            assert_eq!(slow_policies.len(), 2);
            for policy in &default_policies {
                assert_eq!(policy["connect_timeout_ms"], 15_000);
                assert_eq!(policy["response_headers_timeout_ms"], 100_000);
                assert_eq!(policy["stream_idle_timeout_ms"], 600_000);
                assert_eq!(policy["total_timeout_ms"], 120_000);
            }
            for policy in &slow_policies {
                assert_eq!(policy["connect_timeout_ms"], 15_000);
                assert_eq!(policy["response_headers_timeout_ms"], 1_200_000);
                assert_eq!(policy["stream_idle_timeout_ms"], 600_000);
                assert!(policy["total_timeout_ms"].is_null());
            }
        })
        .await;

    // 3) Global HOLON_PROVIDER_STREAM_IDLE_TIMEOUT_MS overrides idle on ALL routes
    //    (including routes with explicit file idle_ms) while keeping per-route headers.
    HTTP_TIMEOUT_ENV_OVERRIDE
        .scope(
            HttpTimeoutEnv {
                http_secs: None,
                body_secs: None,
                idle_ms: Some(5_000),
            },
            async {
                let specs = [
                    ("anthropic", "default", Default::default(), 90_000u64),
                    ("llamacpp", "default", Default::default(), 600_000u64),
                    (
                        "llamacpp",
                        "slow",
                        crate::config::ProviderTimeoutsConfig {
                            text_headers_secs: Some(1200),
                            idle_ms: Some(600_000),
                            ..Default::default()
                        },
                        1_200_000u64,
                    ),
                ];
                for (provider_id, endpoint_id, timeouts, expected_headers) in specs {
                    let stalled_server = spawn_controlled_clock_http_server(
                        1,
                        vec![(Duration::ZERO, SSE_HEADERS.to_vec())],
                        true,
                    )
                    .await;
                    let fixture = anthropic_route_fixture(
                        provider_id,
                        endpoint_id,
                        &stalled_server.url,
                        timeouts,
                    );
                    let provider = AnthropicProvider::from_runtime_config(
                        &fixture.config,
                        "model-x",
                        1024,
                        fixture.home.path(),
                        true,
                        TEST_CLIENT_VERSION,
                    )
                    .unwrap()
                    .with_http_trace_for_tests(ProviderHttpTrace::all_for_tests(
                        fixture.home.path(),
                    ));
                    let start = tokio::time::Instant::now();
                    let err = provider
                        .complete_turn(provider_turn_request())
                        .await
                        .unwrap_err();
                    let elapsed = start.elapsed();
                    drop(stalled_server);
                    ensure_clock_resumed();
                    assert_timeout(&err, "streaming_response_body");
                    assert!(
                        elapsed >= Duration::from_secs(5) && elapsed < Duration::from_secs(8),
                        "global idle env=5s must apply to {provider_id}@{endpoint_id}, got {elapsed:?}"
                    );
                    let policies = read_trace_timeout_policies(fixture.home.path());
                    assert_eq!(policies.len(), 1);
                    assert_eq!(policies[0]["stream_idle_timeout_ms"], 5_000);
                    assert_eq!(policies[0]["response_headers_timeout_ms"], expected_headers);
                }
            },
        )
        .await;
}
