use super::{
    api_path, authorization_header_value, decode_chunked_body, decode_or_error, event_stream_path,
    normalize_remote_base_url, parse_http_response, parse_sse_frame, read_http_response_body,
    take_next_sse_frame, validate_header_value, validate_unix_request_target, EventPageResponse,
    EventStreamRequest, EventStreamTransport, LocalEventStream, LocalHttpError,
    StreamEventEnvelope, TuiNetworkPolicy, TUI_LOCAL_NETWORK_POLICY, TUI_REMOTE_NETWORK_POLICY,
};
use holon_domain::RuntimeErrorDomain;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

#[test]
fn workspace_control_wire_defaults_match_tool_args() {
    use crate::wire::{
        CreateWorktreeExistingPolicy, CreateWorktreeRequest, RemoveWorktreeBranchPolicy,
        RemoveWorktreeRequest, SwitchWorkspaceRequest,
    };

    // Switch body accepts the full SwitchWorkspaceArgs selector set.
    let switch: SwitchWorkspaceRequest = serde_json::from_str(
        r#"{"workspace_id":"ws_1","execution_root_id":null,"path":null,"cwd":"/tmp"}"#,
    )
    .unwrap();
    assert_eq!(switch.workspace_id.as_deref(), Some("ws_1"));
    assert_eq!(switch.cwd.as_deref(), Some("/tmp"));
    assert!(serde_json::from_str::<SwitchWorkspaceRequest>(r#"{"unknown":true}"#).is_err());

    // CreateWorktreeArgs parity: activate defaults to true and on_existing
    // defaults to reuse; policies use snake_case.
    let create: CreateWorktreeRequest =
        serde_json::from_str(r#"{"workspace_id":"ws_1","branch":"fix","base_ref":"HEAD"}"#)
            .unwrap();
    assert!(create.activate);
    assert_eq!(create.on_existing, None);
    let create: CreateWorktreeRequest = serde_json::from_str(
        r#"{"workspace_id":"ws_1","branch":"fix","base_ref":"HEAD","activate":false,"on_existing":"error"}"#,
    )
    .unwrap();
    assert!(!create.activate);
    assert_eq!(
        create.on_existing,
        Some(CreateWorktreeExistingPolicy::Error)
    );

    // RemoveWorktreeArgs parity: branch_policy defaults to keep.
    let remove: RemoveWorktreeRequest = serde_json::from_str(r#"{"path":"/tmp/wt"}"#).unwrap();
    assert_eq!(remove.path.as_deref(), Some("/tmp/wt"));
    assert_eq!(remove.branch_policy, None);
    let remove: RemoveWorktreeRequest =
        serde_json::from_str(r#"{"execution_root_id":"er_1","branch_policy":"delete_if_merged"}"#)
            .unwrap();
    assert_eq!(
        remove.branch_policy,
        Some(RemoveWorktreeBranchPolicy::DeleteIfMerged)
    );
}

#[test]
fn deletion_resource_history_preserves_opaque_ids() {
    let path = "/control/agent-deletions/resources";
    assert_eq!(super::deletion_resources_path(None).unwrap(), path);
    assert!(super::deletion_resources_path(Some(("", 7))).is_err());
    for id in ["deletion:child-terminal:lease_1", "a+b&incarnation=2#%"] {
        let target = super::deletion_resources_path(Some((id, 7))).unwrap();
        let url = url::Url::parse(&format!("http://localhost{target}")).unwrap();
        assert_eq!(url.path(), path);
        assert_eq!(
            url.query_pairs().into_owned().collect::<Vec<_>>(),
            [
                ("deletion_id".into(), id.into()),
                ("incarnation".into(), "7".into())
            ]
        );
    }
    let filtered = super::deletion_resources_path_filtered(
        Some(("deletion:child-terminal:lease_1", 3)),
        true,
        Some("er_shared_1"),
    )
    .unwrap();
    let url = url::Url::parse(&format!("http://localhost{filtered}")).unwrap();
    assert_eq!(url.path(), path);
    assert_eq!(
        url.query_pairs().into_owned().collect::<Vec<_>>(),
        [
            (
                "deletion_id".into(),
                "deletion:child-terminal:lease_1".into()
            ),
            ("incarnation".into(), "3".into()),
            ("include_incomplete".into(), "true".into()),
            ("execution_root_id".into(), "er_shared_1".into()),
        ]
    );
    assert!(super::deletion_resources_path_filtered(None, true, Some("")).is_err());
}

#[test]
fn api_paths_match_the_nested_router_root() {
    assert_eq!(api_path("/"), "/api");
    assert_eq!(api_path("/api"), "/api");
    assert_eq!(api_path("/agents/list"), "/api/agents/list");
    assert_eq!(api_path("/api/agents/list"), "/api/agents/list");
}

#[tokio::test]
async fn event_page_resource_error_is_not_automatically_retried() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&requests);
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 2048];
            let count = socket.read(&mut request).await.unwrap();
            let request = std::str::from_utf8(&request[..count]).unwrap();
            assert!(request.starts_with("GET /api/agents/default/events?"));
            assert!(request.contains("after_seq=4"));
            observed.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"ok":false,"error":"ResourceExhausted: Event-page canonical input","code":"event_page_resource_exhausted","domain":"runtime","retryable":false}"#;
            let response = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let client = super::LocalClient::remote(
        super::ConnectionConfig {
            home_dir: Default::default(),
            default_agent_id: "default".into(),
            socket_path: Default::default(),
            control_token: None,
            http_addr: addr.to_string(),
        },
        format!("http://{addr}"),
        "event-page-test-token",
    )
    .unwrap();
    let error = client
        .agent_events_page(
            "default",
            super::EventPageRequest {
                after_seq: Some(4),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    let error = error.downcast_ref::<LocalHttpError>().unwrap();
    assert_eq!(error.status_code, 500);
    assert!(error.has_code("event_page_resource_exhausted"));
    assert_eq!(error.domain, Some(RuntimeErrorDomain::Runtime));
    assert_eq!(error.retryable, Some(false));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

#[test]
fn event_page_response_accepts_legacy_pages_without_scan_cursors() {
    let page: EventPageResponse = serde_json::from_value(serde_json::json!({
        "events": [],
        "oldest_seq": null,
        "newest_seq": null,
        "cursor_seq": 100,
        "has_older": false,
        "has_newer": true,
        "order": "asc",
        "limit": 128
    }))
    .unwrap();

    assert_eq!(page.next_before_seq, None);
    assert_eq!(page.next_after_seq, None);
    assert_eq!(page.cursor_seq, Some(100));
    assert!(page.has_newer);
}

#[test]
fn event_page_response_preserves_empty_page_scan_cursors() {
    for (order, next_before_seq, next_after_seq) in
        [("desc", Some(40), None), ("asc", None, Some(60))]
    {
        let page: EventPageResponse = serde_json::from_value(serde_json::json!({
            "events": [],
            "oldest_seq": null,
            "newest_seq": null,
            "next_before_seq": next_before_seq,
            "next_after_seq": next_after_seq,
            "cursor_seq": 100,
            "has_older": true,
            "has_newer": true,
            "order": order,
            "limit": 128
        }))
        .unwrap();

        assert_eq!(page.next_before_seq, next_before_seq);
        assert_eq!(page.next_after_seq, next_after_seq);
        assert_eq!(page.oldest_seq, None);
        assert_eq!(page.newest_seq, None);
        assert!(page.has_older && page.has_newer);
    }
}

#[test]
fn remote_connect_url_rejects_unspecified_hosts() {
    assert!(normalize_remote_base_url("http://0.0.0.0:7878".into()).is_err());
    assert!(normalize_remote_base_url("http://[::]:7878".into()).is_err());
}

#[test]
fn remote_connect_url_normalizes_trailing_slash() {
    assert_eq!(
        normalize_remote_base_url("http://example.test:7878/".into()).unwrap(),
        "http://example.test:7878"
    );
}

#[test]
fn remote_policy_has_longer_timeouts_than_local_policy() {
    assert!(TUI_REMOTE_NETWORK_POLICY.connect_timeout > TUI_LOCAL_NETWORK_POLICY.connect_timeout);
    assert!(
        TUI_REMOTE_NETWORK_POLICY.read_idle_timeout > TUI_LOCAL_NETWORK_POLICY.read_idle_timeout
    );
}

#[test]
fn parse_http_response_decodes_chunked_body() {
    let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntest\r\n0\r\n\r\n";
    let parsed = parse_http_response(raw).unwrap();
    assert_eq!(parsed.status_code, 200);
    assert_eq!(parsed.body, b"test");
}

#[test]
fn decode_chunked_body_rejects_truncated_payload() {
    let err = decode_chunked_body(b"4\r\nte").unwrap_err().to_string();
    assert!(err.contains("truncated chunk"));
}

#[test]
fn decode_or_error_includes_code_and_hint_for_stopped_agent() {
    let err = decode_or_error(
            409,
            br#"{"ok":false,"error":"agent default is stopped; start first","code":"agent_stopped","hint":"start with `holon agent start default`"}"#.to_vec(),
            "/control/agents/default/prompt",
        )
        .unwrap_err();
    let rendered = err.to_string();
    let typed = err.downcast_ref::<LocalHttpError>().unwrap();
    assert_eq!(typed.status_code, 409);
    assert!(typed.has_code("agent_stopped"));
    assert_eq!(
        typed.hint.as_deref(),
        Some("start with `holon agent start default`")
    );
    assert!(rendered.contains("agent default is stopped; start first"));
    assert!(rendered.contains("[agent_stopped]"));
    assert!(rendered.contains("Hint: start with `holon agent start default`"));
}

#[test]
fn decode_or_error_reads_runtime_taxonomy_and_correlation() {
    let err = decode_or_error(
            404,
            br#"{"ok":false,"error":"task task_123 not found","code":"task_not_found","domain":"not_found","retryable":false,"context":{"task_id":"task_123"},"correlation":{"message_id":"msg_123","turn_id":"turn_123"}}"#.to_vec(),
            "/agents/default/tasks/task_123",
        )
        .unwrap_err();
    let typed = err.downcast_ref::<LocalHttpError>().unwrap();

    assert_eq!(typed.domain, Some(RuntimeErrorDomain::NotFound));
    assert_eq!(typed.retryable, Some(false));
    assert_eq!(typed.context["task_id"], "task_123");
    assert_eq!(typed.correlation.message_id.as_deref(), Some("msg_123"));
    assert_eq!(typed.correlation.turn_id.as_deref(), Some("turn_123"));
}

#[test]
fn decode_or_error_falls_back_to_plain_error_message() {
    let err = decode_or_error(
        500,
        br#"{"ok":false,"error":"internal exploded"}"#.to_vec(),
        "/control/runtime/status",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("internal exploded"));
    assert!(!err.contains("Hint:"));
}

#[test]
fn decode_or_error_preserves_top_level_extensions_without_fixed_fields() {
    let err = decode_or_error(
        409,
        br#"{"ok":false,"error":"conversation reset is required","code":"conversation_reset_required","hint":"restart from a fresh conversation snapshot","domain":"conflict","retryable":false,"context":{"conversation_id":"conv-1"},"correlation":{"message_id":"msg_1","turn_id":"turn_1"},"reason":"retention_gap","requested_seq":41,"oldest_retained_seq":7,"event_head_seq":99,"snapshot_stale":true,"reset_cursor":{"epoch":"epoch-1","seq":7}}"#.to_vec(),
        "/agents/default/events",
    )
    .unwrap_err();
    let typed = err.downcast_ref::<LocalHttpError>().unwrap();

    assert_eq!(typed.status_code, 409);
    assert_eq!(typed.message, "conversation reset is required");
    assert!(typed.has_code("conversation_reset_required"));
    assert_eq!(
        typed.hint.as_deref(),
        Some("restart from a fresh conversation snapshot")
    );
    assert_eq!(typed.domain, Some(RuntimeErrorDomain::Conflict));
    assert_eq!(typed.retryable, Some(false));
    assert_eq!(typed.context["conversation_id"], "conv-1");
    assert_eq!(typed.correlation.message_id.as_deref(), Some("msg_1"));
    assert_eq!(typed.correlation.turn_id.as_deref(), Some("turn_1"));
    assert_eq!(
        serde_json::to_value(&typed.extensions).unwrap(),
        serde_json::json!({
            "reason": "retention_gap",
            "requested_seq": 41,
            "oldest_retained_seq": 7,
            "event_head_seq": 99,
            "snapshot_stale": true,
            "reset_cursor": {"epoch": "epoch-1", "seq": 7},
        })
    );
    for fixed in [
        "ok",
        "error",
        "code",
        "hint",
        "domain",
        "retryable",
        "context",
        "correlation",
    ] {
        assert!(
            !typed.extensions.contains_key(fixed),
            "{fixed} is a fixed envelope field and must not be an extension"
        );
    }
    // Extensions stay on the error object, out of the human-readable text.
    assert_eq!(
        err.to_string(),
        "/agents/default/events returned HTTP 409: conversation reset is required [conversation_reset_required] Hint: restart from a fresh conversation snapshot"
    );
}

#[test]
fn decode_or_error_leaves_extensions_empty_for_a_fixed_only_envelope() {
    let err = decode_or_error(
        409,
        br#"{"ok":false,"error":"agent default is stopped; start first","code":"agent_stopped"}"#
            .to_vec(),
        "/control/agents/default/prompt",
    )
    .unwrap_err();
    let typed = err.downcast_ref::<LocalHttpError>().unwrap();

    assert!(typed.has_code("agent_stopped"));
    assert!(typed.extensions.is_empty());
}

#[test]
fn decode_or_error_plain_body_fallback_keeps_extensions_empty() {
    let cases: [(&[u8], &str); 5] = [
        (
            b"upstream closed the connection",
            "upstream closed the connection",
        ),
        (
            b"  <html>502 Bad Gateway</html>\n",
            "<html>502 Bad Gateway</html>",
        ),
        (b"\xff\xfe not utf8", "\u{fffd}\u{fffd} not utf8"),
        // Malformed and non-object JSON bodies are not error envelopes.
        (b"{\"ok\":false,\"reason\":", "{\"ok\":false,\"reason\":"),
        (
            b"[{\"reason\":\"retention_gap\",\"requested_seq\":41}]",
            "[{\"reason\":\"retention_gap\",\"requested_seq\":41}]",
        ),
    ];
    for (body, message) in cases {
        let err = decode_or_error(502, body.to_vec(), "/agents/default/events").unwrap_err();
        let typed = err.downcast_ref::<LocalHttpError>().unwrap();

        assert_eq!(typed.status_code, 502);
        assert_eq!(typed.message, message);
        assert_eq!(typed.code, None);
        assert_eq!(typed.hint, None);
        assert_eq!(typed.domain, None);
        assert_eq!(typed.retryable, None);
        assert!(typed.context.is_empty());
        assert_eq!(*typed.correlation, Default::default());
        assert!(typed.extensions.is_empty(), "{message:?}");
    }
}

#[test]
fn event_stream_path_includes_query_parameters() {
    let path = event_stream_path(
        "default",
        &EventStreamRequest {
            after_seq: Some(123),
            limit: Some(20),
        },
    )
    .unwrap();
    assert_eq!(
        path,
        "/api/agents/default/events/stream?limit=20&after_seq=123"
    );
}

#[test]
fn event_stream_path_includes_seq_cursor() {
    let path = event_stream_path(
        "default",
        &EventStreamRequest {
            after_seq: Some(42),
            limit: None,
        },
    )
    .unwrap();
    assert_eq!(path, "/api/agents/default/events/stream?after_seq=42");
}

#[test]
fn validate_unix_request_target_rejects_crlf_injection() {
    let err = validate_unix_request_target("/agents/default/events\r\nInjected: yes")
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid unix event stream request target"));
}

#[test]
fn validate_header_value_rejects_crlf_injection() {
    let err = validate_header_value("Authorization", "Bearer token\r\nInjected: yes")
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid Authorization header value"));
}

#[test]
fn authorization_header_value_rejects_crlf_injection() {
    let err = authorization_header_value("secret\r\nInjected: yes")
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid Authorization header value"));
}

#[test]
fn take_next_sse_frame_supports_lf_and_crlf_delimiters() {
    let mut lf = b"id: evt_1\nevent: ping\ndata: {}\n\nid: evt_2".to_vec();
    let first = take_next_sse_frame(&mut lf).unwrap().unwrap();
    assert_eq!(
        std::str::from_utf8(&first).unwrap(),
        "id: evt_1\nevent: ping\ndata: {}"
    );
    assert_eq!(std::str::from_utf8(&lf).unwrap(), "id: evt_2");

    let mut crlf = b"id: evt_1\r\nevent: ping\r\ndata: {}\r\n\r\n".to_vec();
    let first = take_next_sse_frame(&mut crlf).unwrap().unwrap();
    assert_eq!(
        std::str::from_utf8(&first).unwrap(),
        "id: evt_1\r\nevent: ping\r\ndata: {}"
    );
    assert!(crlf.is_empty());
}

#[tokio::test]
async fn event_stream_idle_timeout_after_opened_stream_without_chunks() {
    let (response, server) = open_test_event_stream(Vec::new(), true).await;
    let mut stream = LocalEventStream {
        transport: EventStreamTransport::Http(response),
        frame_buffer: Vec::new(),
        idle_timeout: Duration::from_millis(25),
        contract_version: holon_domain::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION,
    };

    let err = stream.next_event().await.unwrap_err().to_string();
    server.abort();

    assert!(err.contains("event stream idle timeout after 25ms"));
}

#[tokio::test]
async fn http_body_reader_allows_slow_continuous_chunks() {
    let (response, server) = open_test_event_stream(
        vec![
            ("hello ".into(), Duration::ZERO),
            ("world".into(), Duration::from_millis(20)),
        ],
        false,
    )
    .await;
    let network = TuiNetworkPolicy {
        connect_timeout: Duration::from_millis(50),
        read_idle_timeout: Duration::from_millis(50),
        stream_idle_timeout: Duration::from_millis(50),
    };

    let body = read_http_response_body(response, "/slow-json", network)
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(body, b"hello world");
}

#[tokio::test]
async fn http_body_reader_times_out_on_idle_gap() {
    let (response, server) = open_test_event_stream(Vec::new(), true).await;
    let network = TuiNetworkPolicy {
        connect_timeout: Duration::from_millis(50),
        read_idle_timeout: Duration::from_millis(25),
        stream_idle_timeout: Duration::from_millis(50),
    };

    let err = read_http_response_body(response, "/idle-json", network)
        .await
        .unwrap_err()
        .to_string();
    server.abort();

    assert!(err.contains("read idle timeout after 25ms for /idle-json"));
}

#[tokio::test]
async fn sse_comment_heartbeat_does_not_emit_event_and_preserves_liveness() {
    let event = StreamEventEnvelope {
        projection_effect: None,
        event_log_epoch: Some("epoch-test".into()),
        payload_schema: None,
        payload_schema_version: None,
        id: "evt-1".into(),
        event_seq: 1,
        ts: chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
        agent_id: "agent-1".into(),
        event_type: "agent_message".into(),
        payload: serde_json::json!({"body": "hello"}),
    };
    let event_frame = format!(
        "id: evt-1\nevent: message\ndata: {}\n\n",
        serde_json::to_string(&event).unwrap()
    );
    let (response, server) = open_test_event_stream(
        vec![
            (": heartbeat\n\n".into(), Duration::ZERO),
            (event_frame, Duration::from_millis(25)),
        ],
        false,
    )
    .await;
    let mut stream = LocalEventStream {
        transport: EventStreamTransport::Http(response),
        frame_buffer: Vec::new(),
        idle_timeout: Duration::from_millis(50),
        contract_version: holon_domain::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION,
    };

    let received = stream.next_event().await.unwrap();
    server.await.unwrap();

    assert_eq!(received.id, "evt-1");
    assert_eq!(received.event, "message");
}

async fn open_test_event_stream(
    chunks: Vec<(String, Duration)>,
    hold_open: bool,
) -> (reqwest::Response, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 1024];
        let _ = tokio::time::timeout(Duration::from_secs(1), socket.read(&mut request)).await;
        socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await
                .unwrap();
        for (chunk, delay) in chunks {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            write_http_chunk(&mut socket, chunk.as_bytes()).await;
        }
        if hold_open {
            tokio::time::sleep(Duration::from_secs(60)).await;
        } else {
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        }
    });
    let response = reqwest::Client::new()
        .get(format!("http://{addr}/events"))
        .send()
        .await
        .unwrap();

    (response, server)
}

async fn write_http_chunk(socket: &mut TcpStream, body: &[u8]) {
    socket
        .write_all(format!("{:X}\r\n", body.len()).as_bytes())
        .await
        .unwrap();
    socket.write_all(body).await.unwrap();
    socket.write_all(b"\r\n").await.unwrap();
}

#[test]
fn parse_sse_frame_ignores_comments_and_multiline_data() {
    let frame = b": heartbeat\nid: 1\nevent: message_admitted\ndata: {\"id\":\"evt_123\",\ndata: \"event_seq\":1,\ndata: \"ts\":\"2026-04-19T08:00:00Z\",\ndata: \"agent_id\":\"default\",\ndata: \"type\":\"message_admitted\",\ndata: \"payload\":{}}\n";
    let parsed = parse_sse_frame(
        frame,
        holon_domain::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION,
    )
    .unwrap()
    .unwrap();
    assert_eq!(parsed.id, "1");
    assert_eq!(parsed.event, "message_admitted");
    assert_eq!(parsed.data.event_type, "message_admitted");
    assert_eq!(parsed.data.agent_id, "default");
}

async fn spawn_workspace_compat_mock_server(
    status_body: Option<serde_json::Value>,
    switch_body: serde_json::Value,
) -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded_task = recorded.clone();
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let Ok(n) = socket.read(&mut buf).await else {
                break;
            };
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or_default().to_string();
            recorded_task.lock().unwrap().push(first_line.clone());

            let (status_line, body_str) = if first_line
                .starts_with("GET /api/control/runtime/status ")
            {
                match &status_body {
                    Some(body) => ("HTTP/1.1 200 OK", serde_json::to_string(body).unwrap()),
                    None => (
                        "HTTP/1.1 404 Not Found",
                        serde_json::json!({
                            "error": {
                                "code": "not_found",
                                "message": "legacy server has no status endpoint"
                            }
                        })
                        .to_string(),
                    ),
                }
            } else if first_line.starts_with("POST /api/control/agents/agent-a/workspace/switch ") {
                (
                    "HTTP/1.1 200 OK",
                    serde_json::to_string(&switch_body).unwrap(),
                )
            } else {
                (
                    "HTTP/1.1 404 Not Found",
                    serde_json::json!({"error":{"code":"not_found","message":"unexpected route"}})
                        .to_string(),
                )
            };

            let response = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                body_str.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (format!("http://{addr}"), recorded, server)
}

fn minimal_runtime_status_json(
    workspace_capabilities: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut obj = serde_json::json!({
        "ok": true,
        "healthy": true,
        "pid": 42,
        "home_dir": "/tmp/holon-home",
        "socket_path": "/tmp/holon.sock",
        "http_addr": "127.0.0.1:7878",
        "started_at": "2026-04-19T08:00:00Z",
        "config_fingerprint": "fp_test",
        "product_version": "0.64.0",
        "control_protocol_version": 1
    });
    if let Some(caps) = workspace_capabilities {
        obj.as_object_mut()
            .unwrap()
            .insert("workspace_capabilities".to_string(), caps);
    }
    obj
}

fn minimal_switch_workspace_result_json() -> serde_json::Value {
    serde_json::json!({
        "disposition": "switched",
        "workspace_id": "ws_1",
        "workspace_anchor": "/tmp/repo",
        "execution_root_id": "er_1",
        "execution_root": "/tmp/repo",
        "cwd": "/tmp/repo",
        "projection_kind": "canonical_root",
        "intent": "write",
        "exclusive": false,
        "effective_access": "read_write"
    })
}

fn test_http_client(base_url: String) -> super::LocalClient {
    let config = super::ConnectionConfig {
        home_dir: std::path::PathBuf::from("/tmp/holon-test-home"),
        default_agent_id: "default".to_string(),
        socket_path: std::path::PathBuf::from("/tmp/holon-test-nonexistent.sock"),
        control_token: Some("test-token".to_string()),
        http_addr: "127.0.0.1:0".to_string(),
    };
    super::LocalClient::remote(config, base_url, "test-token").unwrap()
}

#[test]
fn workspace_server_semantics_distinguishes_new_legacy_and_unknown_servers() {
    use super::LocalClient;
    use crate::wire::RuntimeStatusResponse;
    use holon_domain::execution_types::WorkspaceProjectionKind;
    use holon_domain::{
        WorkspaceActiveProjection, WorkspaceCapabilities, WorkspaceServerSemantics,
        WorkspaceStateResult, WorkspaceUsageIntent,
    };

    // 1. New server explicitly proving non_exclusive_write: true.
    let new_status: RuntimeStatusResponse = serde_json::from_value(minimal_runtime_status_json(
        Some(serde_json::to_value(WorkspaceCapabilities::current()).unwrap()),
    ))
    .unwrap();
    assert_eq!(
        LocalClient::classify_workspace_server_semantics(Some(&new_status), None),
        WorkspaceServerSemantics::NonExclusiveMultiWriter
    );

    // 2. Server explicitly advertising non_exclusive_write: false -> LegacyExclusive.
    let legacy_caps_status: RuntimeStatusResponse =
        serde_json::from_value(minimal_runtime_status_json(Some(serde_json::json!({
            "non_exclusive_write": false,
            "usage_intent_surface": false
        }))))
        .unwrap();
    assert_eq!(
        LocalClient::classify_workspace_server_semantics(Some(&legacy_caps_status), None),
        WorkspaceServerSemantics::LegacyExclusive
    );

    // 3. Old server omitting workspace_capabilities -> Unknown when status alone.
    let missing_caps_status: RuntimeStatusResponse =
        serde_json::from_value(minimal_runtime_status_json(None)).unwrap();
    assert_eq!(
        LocalClient::classify_workspace_server_semantics(Some(&missing_caps_status), None),
        WorkspaceServerSemantics::Unknown
    );

    // 4. Old server omitting workspace_capabilities in state but returning legacy
    // exclusive_write active access_mode -> LegacyExclusive.
    let legacy_state: WorkspaceStateResult = serde_json::from_value(serde_json::json!({
        "agent_id": "agent-a",
        "attached_workspace_ids": ["ws_1"],
        "workspaces": [],
        "active": {
            "workspace_id": "ws_1",
            "workspace_anchor": "/tmp/repo",
            "execution_root_id": "er_1",
            "execution_root": "/tmp/repo",
            "projection_kind": "canonical_root",
            "cwd": "/tmp/repo",
            "access_mode": "exclusive_write",
            "occupancy_id": "occ_legacy"
        },
        "execution_roots": [],
        "occupancies": []
    }))
    .unwrap();
    assert_eq!(
        legacy_state.server_semantics(),
        WorkspaceServerSemantics::LegacyExclusive
    );
    assert_eq!(
        LocalClient::classify_workspace_server_semantics(
            Some(&missing_caps_status),
            Some(&legacy_state)
        ),
        WorkspaceServerSemantics::LegacyExclusive
    );

    // 5. Unknown server omitting both workspace_capabilities and legacy exclusive signals.
    let unknown_state = WorkspaceStateResult {
        agent_id: "agent-a".to_string(),
        attached_workspace_ids: vec!["ws_1".to_string()],
        workspaces: Vec::new(),
        active: Some(WorkspaceActiveProjection {
            workspace_id: "ws_1".to_string(),
            workspace_anchor: std::path::PathBuf::from("/tmp/repo"),
            execution_root_id: "er_1".to_string(),
            execution_root: std::path::PathBuf::from("/tmp/repo"),
            projection_kind: WorkspaceProjectionKind::CanonicalRoot,
            projection_metadata: None,
            cwd: std::path::PathBuf::from("/tmp/repo"),
            intent: Some(WorkspaceUsageIntent::Read),
            exclusive: Some(false),
            effective_access: None,
            access_mode: None,
            occupancy_id: None,
        }),
        execution_roots: Vec::new(),
        usage: Vec::new(),
        occupancies: Vec::new(),
        workspace_capabilities: None,
        summary_text: None,
    };
    assert_eq!(
        unknown_state.server_semantics(),
        WorkspaceServerSemantics::Unknown
    );
}

#[tokio::test]
async fn new_client_refuses_shared_write_against_old_server_with_zero_side_effects() {
    use crate::wire::SwitchWorkspaceRequest;
    use holon_domain::execution_types::WorkspaceAccessMode;
    use holon_domain::WorkspaceUsageIntent;

    // Case A: Old server omits `workspace_capabilities` in /api/control/runtime/status.
    let (base_url, recorded, server) = spawn_workspace_compat_mock_server(
        Some(minimal_runtime_status_json(None)),
        minimal_switch_workspace_result_json(),
    )
    .await;
    let client = test_http_client(base_url);

    // Explicit non-exclusive write must fail BEFORE issuing any POST mutation.
    let err = client
        .switch_workspace(
            "agent-a",
            SwitchWorkspaceRequest {
                workspace_id: Some("ws_1".to_string()),
                intent: Some(WorkspaceUsageIntent::Write),
                exclusive: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect_err("old server without capability proof must refuse shared write");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("lacks non-exclusive workspace capability proof")
            && msg.contains("legacy or unknown")
            && msg.contains("without side effects"),
        "unexpected error: {msg}"
    );

    // Default switch (omitting intent/access_mode) must also fail BEFORE POST.
    let default_err = client
        .switch_workspace(
            "agent-a",
            SwitchWorkspaceRequest {
                workspace_id: Some("ws_1".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect_err("default write switch against unproven server must fail closed");
    assert!(format!("{default_err:#}").contains("without side effects"));

    // Strictly read-only request (`intent: read` or legacy `shared_read`) is still permitted.
    let read_res = client
        .switch_workspace(
            "agent-a",
            SwitchWorkspaceRequest {
                workspace_id: Some("ws_1".to_string()),
                access_mode: Some(WorkspaceAccessMode::SharedRead),
                ..Default::default()
            },
        )
        .await
        .expect("read-only switch remains compatible with old server");
    assert_eq!(read_res.workspace_id, "ws_1");

    let requests = recorded.lock().unwrap().clone();
    let post_count = requests
        .iter()
        .filter(|line| line.starts_with("POST "))
        .count();
    assert_eq!(
        post_count, 1,
        "only the read-only switch should issue a POST; write/default attempts must have zero POST side effects: {requests:?}"
    );
    server.abort();
}

#[tokio::test]
async fn new_client_refuses_shared_write_when_capability_false_or_status_missing_with_zero_posts() {
    use crate::wire::SwitchWorkspaceRequest;
    use holon_domain::WorkspaceUsageIntent;

    // Case B: Server explicitly advertises non_exclusive_write: false.
    let (base_url, recorded, server) = spawn_workspace_compat_mock_server(
        Some(minimal_runtime_status_json(Some(serde_json::json!({
            "non_exclusive_write": false,
            "usage_intent_surface": true
        })))),
        minimal_switch_workspace_result_json(),
    )
    .await;
    let client = test_http_client(base_url);
    let err = client
        .switch_workspace(
            "agent-a",
            SwitchWorkspaceRequest {
                workspace_id: Some("ws_1".to_string()),
                intent: Some(WorkspaceUsageIntent::Write),
                ..Default::default()
            },
        )
        .await
        .expect_err("non_exclusive_write=false must block shared write");
    assert!(format!("{err:#}").contains("legacy exclusive workspace semantics"));
    assert!(
        recorded
            .lock()
            .unwrap()
            .iter()
            .all(|line| !line.starts_with("POST ")),
        "zero POSTs expected when non_exclusive_write is false"
    );
    server.abort();

    // Case C: Old server returns 404 on /api/control/runtime/status.
    let (base_url, recorded, server) =
        spawn_workspace_compat_mock_server(None, minimal_switch_workspace_result_json()).await;
    let client = test_http_client(base_url);
    let err = client
        .switch_workspace(
            "agent-a",
            SwitchWorkspaceRequest {
                workspace_id: Some("ws_1".to_string()),
                intent: Some(WorkspaceUsageIntent::Write),
                ..Default::default()
            },
        )
        .await
        .expect_err("unverifiable status probe must block shared write");
    assert!(format!("{err:#}").contains("without side effects"));
    assert!(
        recorded
            .lock()
            .unwrap()
            .iter()
            .all(|line| !line.starts_with("POST ")),
        "zero POSTs expected when status probe fails"
    );
    server.abort();

    // Case D: New server proves non_exclusive_write: true -> shared write succeeds.
    let (base_url, recorded, server) = spawn_workspace_compat_mock_server(
        Some(minimal_runtime_status_json(Some(serde_json::json!({
            "non_exclusive_write": true,
            "usage_intent_surface": true
        })))),
        minimal_switch_workspace_result_json(),
    )
    .await;
    let client = test_http_client(base_url);
    let result = client
        .switch_workspace(
            "agent-a",
            SwitchWorkspaceRequest {
                workspace_id: Some("ws_1".to_string()),
                intent: Some(WorkspaceUsageIntent::Write),
                exclusive: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("new server with capability proof must allow non-exclusive write");
    assert_eq!(result.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(result.exclusive, Some(false));
    assert!(result.access_mode.is_none());
    assert_eq!(
        recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("POST "))
            .count(),
        1
    );
    server.abort();
}

#[test]
fn local_http_error_captures_request_id_and_formats_redacted_deletion_diagnostics() {
    let body = r#"{"ok":false,"error":"SELECT * FROM secret WHERE p='/var/secret/db' Bearer sk-123","code":"runtime_db_error","domain":"storage","retryable":false,"context":{"actor":"control_request","operation":"deletion_response.resource_counts","deletion_stage":"read_after_submit","phase":"read_after_submit","deletion_accepted":"accepted","persistence_certainty":"unknown","sqlite_code_status":"missing","error_category":"runtime_internal","sql":"SELECT secret"}}"#;
    let raw_http = format!(
        "HTTP/1.1 500 Internal Server Error\r\n\
         Content-Type: application/json\r\n\
         x-request-id: req_delete_attr_01\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {body}",
        body.len()
    );

    let parsed =
        crate::parse_http_response_strict(raw_http.as_bytes()).expect("parse strict HTTP/1.1");
    assert_eq!(parsed.request_id.as_deref(), Some("req_delete_attr_01"));

    let err = crate::decode_or_error_with_request_id(
        parsed.status_code,
        parsed.body,
        "/api/control/agents/reborn-cli",
        parsed.request_id,
    )
    .expect_err("500 must return LocalHttpError");
    let http_err = err.downcast_ref::<LocalHttpError>().unwrap();
    assert_eq!(http_err.request_id.as_deref(), Some("req_delete_attr_01"));

    let diag = http_err.format_sanitized_deletion_diagnostics(
        "agent_deletion.delete_request",
        "unknown",
        "unknown",
    );
    assert!(diag.contains("request_id=req_delete_attr_01"), "{diag}");
    assert!(
        diag.contains("operation=deletion_response.resource_counts"),
        "{diag}"
    );
    assert!(diag.contains("deletion_stage=read_after_submit"), "{diag}");
    assert!(diag.contains("deletion_accepted=accepted"), "{diag}");
    assert!(diag.contains("persistence_certainty=unknown"), "{diag}");
    assert!(diag.contains("sqlite_code_status=missing"), "{diag}");
    assert!(!diag.contains("sqlite_code="), "{diag}");
    assert!(diag.contains("error_category=runtime_internal"), "{diag}");

    let sanitized_display = http_err
        .with_sanitized_public_deletion_display()
        .to_string();
    assert!(
        sanitized_display.contains("runtime database operation failed [runtime_db_error]"),
        "{sanitized_display}"
    );
    for output in [&diag, &sanitized_display] {
        for forbidden in ["SELECT", "/var/secret", "Bearer", "sk-123"] {
            assert!(
                !output.contains(forbidden),
                "output leaked {forbidden:?}: {output}"
            );
        }
    }

    // Known error codes preserve static messages and context-consistent static recovery
    // guidance while dropping poisoned server-provided message/hint strings.
    // 1. Pre-acceptance / unknown-acceptance codes:
    for (known_code, accepted_ctx, certainty_ctx, expected_msg, expected_hint) in [
        (
            "runtime_db_outcome_unknown",
            "unknown",
            "indeterminate",
            "runtime database operation outcome is unknown",
            "reconcile whether the operation already took effect before resubmitting",
        ),
        (
            "runtime_db_locked",
            "unknown",
            "indeterminate",
            "runtime database is locked",
            "inspect the original operation's transaction outcome before retrying",
        ),
        (
            "agent_reconciliation_pending",
            "not_accepted",
            "definitely_not_committed",
            "target agent is awaiting reconciliation of a prior mutation",
            "retry after reconciliation completes",
        ),
        (
            "runtime_db_busy",
            "not_accepted",
            "definitely_not_committed",
            "runtime database is temporarily busy",
            "retry the operation after the confirmed rollback",
        ),
        (
            "runtime_db_busy",
            "unknown",
            "unknown",
            "runtime database is temporarily busy",
            "inspect current deletion status before retrying",
        ),
    ] {
        let mut known_err = http_err.clone();
        known_err.code = Some(known_code.to_owned());
        known_err
            .context
            .insert("deletion_accepted".into(), accepted_ctx.to_owned());
        known_err.context.remove("commit_state");
        known_err
            .context
            .insert("persistence_certainty".into(), certainty_ctx.to_owned());
        known_err.message = "SELECT * FROM /var/secret/msg.db Bearer sk-msg-99".into();
        known_err.hint = Some("inspect /var/secret/hint.db with Bearer sk-hint-99".into());
        let rendered = known_err
            .with_sanitized_public_deletion_display()
            .to_string();
        assert!(rendered.contains(expected_msg), "{rendered}");
        assert!(rendered.contains(&format!("[{known_code}]")), "{rendered}");
        assert!(
            rendered.contains(&format!("Hint: {expected_hint}")),
            "{rendered}"
        );
        if !(accepted_ctx == "not_accepted" && certainty_ctx == "definitely_not_committed") {
            assert!(!rendered.contains("confirmed rollback"), "{rendered}");
        }
        for forbidden in ["/var/secret", "Bearer", "sk-msg-99", "sk-hint-99"] {
            assert!(!rendered.contains(forbidden), "{rendered}");
        }
    }

    // 2. Post-acceptance `read_after_submit` reader timeout (`runtime_db_busy` with
    //    `deletion_accepted=accepted`, `commit_state=committed`, `persistence_certainty=unknown`)
    //    MUST NOT claim a rollback occurred or instruct the operator to retry/resubmit.
    let mut accepted_busy_err = http_err.clone();
    accepted_busy_err.code = Some("runtime_db_busy".into());
    accepted_busy_err.retryable = Some(true);
    accepted_busy_err
        .context
        .insert("deletion_stage".into(), "read_after_submit".into());
    accepted_busy_err
        .context
        .insert("deletion_accepted".into(), "accepted".into());
    accepted_busy_err
        .context
        .insert("commit_state".into(), "committed".into());
    accepted_busy_err
        .context
        .insert("persistence_certainty".into(), "unknown".into());
    let accepted_busy_display = accepted_busy_err
        .with_sanitized_public_deletion_display()
        .to_string();
    assert!(
        accepted_busy_display.contains("runtime database is temporarily busy [runtime_db_busy]"),
        "{accepted_busy_display}"
    );
    assert!(
        accepted_busy_display
            .contains("Hint: inspect current deletion status; deletion was already accepted"),
        "{accepted_busy_display}"
    );
    for misleading in ["rollback", "retry", "resubmit"] {
        assert!(
            !accepted_busy_display
                .to_ascii_lowercase()
                .contains(misleading),
            "accepted deletion display must not contain {misleading:?}: {accepted_busy_display}"
        );
    }

    // Poisoned / unrecognized server-controlled `code` values (both multi-word SQL/path
    // payloads and single-token credential strings) are dropped from `code_suffix()` and
    // normalized to `code=unknown` in `deletion_diagnostics`.
    for poisoned_code in [
        "SELECT * FROM /var/secret/code.db Authorization: Bearer sk-code-99",
        "Bearer:sk-code-token-99",
    ] {
        let mut poisoned_err = http_err.clone();
        poisoned_err.code = Some(poisoned_code.to_owned());
        let poisoned_display = poisoned_err
            .with_sanitized_public_deletion_display()
            .to_string();
        let poisoned_diag = poisoned_err.format_sanitized_deletion_diagnostics(
            "agent_deletion.delete_request",
            "unknown",
            "unknown",
        );
        assert!(
            poisoned_display.contains("public agent deletion failed"),
            "{poisoned_display}"
        );
        assert!(!poisoned_display.contains('['), "{poisoned_display}");
        assert!(poisoned_diag.contains("code=unknown"), "{poisoned_diag}");
        for surface in [&poisoned_display, &poisoned_diag] {
            for forbidden in [
                "SELECT",
                "/var/secret",
                "Bearer",
                "sk-code-99",
                "sk-code-token-99",
            ] {
                assert!(
                    !surface.contains(forbidden),
                    "poisoned code leaked {forbidden:?}: {surface}"
                );
            }
        }
    }
}
