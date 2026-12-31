use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

fn local_config(http_addr: String, socket_path: PathBuf) -> ConnectionConfig {
    ConnectionConfig {
        home_dir: PathBuf::new(),
        default_agent_id: "agent".into(),
        socket_path,
        control_token: Some("test-token".into()),
        http_addr,
    }
}

async fn read_full_http_request<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> String {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await.unwrap();
        assert_ne!(read, 0, "client closed before finishing HTTP headers");
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap();
        }
        headers.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body).await.unwrap();
    format!("{headers}{}", String::from_utf8_lossy(&body))
}

#[tokio::test(start_paused = true)]
async fn connector_call_without_timeout_waits_past_10s_read_idle_and_succeeds() {
    let (stream, mut daemon) = tokio::io::duplex(512);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "slow_upload" }),
    )
    .unwrap();

    let (result, ()) = tokio::join!(
        client.send_daemon_http1_connector_call(
            stream,
            &request,
            true,
            "localhost",
            "unix-socket",
            None,
            None,
        ),
        async {
            let received = read_full_http_request(&mut daemon).await;
            assert!(received.starts_with(
                "POST /api/control/agents/agent/connectors/demo/tools/call HTTP/1.1\r\n"
            ));
            tokio::time::sleep(TUI_LOCAL_NETWORK_POLICY.read_idle_timeout + Duration::from_secs(5))
                .await;
            let body = r#"{"ok":true,"result":{"delivered":true}}"#;
            daemon
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            daemon.shutdown().await.unwrap();
        }
    );

    let (body, framed) = result.unwrap();
    assert!(framed);
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["result"]["delivered"], true);
}

#[tokio::test(start_paused = true)]
async fn connector_call_without_timeout_preserves_server_error_after_10s() {
    let (stream, mut daemon) = tokio::io::duplex(512);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "slow_fail" }),
    )
    .unwrap();

    let (result, ()) = tokio::join!(
        client.send_daemon_http1_connector_call(
            stream,
            &request,
            true,
            "localhost",
            "unix-socket",
            None,
            None,
        ),
        async {
            let _ = read_full_http_request(&mut daemon).await;
            tokio::time::sleep(TUI_LOCAL_NETWORK_POLICY.read_idle_timeout + Duration::from_secs(5))
                .await;
            let body = r#"{"ok":false,"error":"connector request timed out","code":"mcp_timeout"}"#;
            daemon
                .write_all(
                    format!(
                        "HTTP/1.1 504 Gateway Timeout\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            daemon.shutdown().await.unwrap();
        }
    );

    let err = result.unwrap_err();
    assert!(
        err.downcast_ref::<ControlRequestError>().is_none(),
        "valid HTTP error must not be reclassified as transport error: {err}"
    );
    let http = err.downcast_ref::<LocalHttpError>().unwrap();
    assert_eq!(http.status_code, 504);
    assert!(http.has_code("mcp_timeout"));
}

#[tokio::test(start_paused = true)]
async fn connector_call_with_explicit_timeout_over_10s_succeeds() {
    let (stream, mut daemon) = tokio::io::duplex(512);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "slow_ok" }),
    )
    .unwrap();
    let limit = Duration::from_secs(20);
    let deadline = tokio::time::Instant::now() + limit;

    let (result, ()) = tokio::join!(
        client.send_daemon_http1_connector_call(
            stream,
            &request,
            true,
            "localhost",
            "unix-socket",
            Some(limit),
            Some(deadline),
        ),
        async {
            let _ = read_full_http_request(&mut daemon).await;
            tokio::time::sleep(Duration::from_secs(15)).await;
            let body = r#"{"ok":true}"#;
            daemon
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            daemon.shutdown().await.unwrap();
        }
    );

    let (body, _) = result.unwrap();
    assert_eq!(body, br#"{"ok":true}"#);
}

#[tokio::test(start_paused = true)]
async fn connector_call_timeout_after_write_reports_result_unknown_and_no_auto_retry() {
    let (stream, mut daemon) = tokio::io::duplex(512);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "send_document" }),
    )
    .unwrap();
    let limit = Duration::from_millis(500);
    let deadline = tokio::time::Instant::now() + limit;

    let server = tokio::spawn(async move {
        let _ = read_full_http_request(&mut daemon).await;
        // Wait for the client to disconnect when its operation-scoped timeout fires.
        let mut buf = [0u8; 16];
        let read = daemon.read(&mut buf).await.unwrap();
        assert_eq!(read, 0, "client timeout must drop the stream");
    });

    let err = client
        .send_daemon_http1_connector_call(
            stream,
            &request,
            true,
            "localhost",
            "unix-socket",
            Some(limit),
            Some(deadline),
        )
        .await
        .unwrap_err();
    server.await.unwrap();

    let typed = err.downcast_ref::<ControlRequestError>().unwrap();
    assert_eq!(
        typed.kind,
        ControlRequestFailureKind::ConnectorCallResultUnknown
    );
    assert!(typed.has_code(CONNECTOR_CALL_RESULT_UNKNOWN_CODE));
    let rendered = typed.to_string();
    assert!(
        rendered.contains("connector_call_result_unknown"),
        "{rendered}"
    );
    assert!(rendered.contains("result is unknown"), "{rendered}");
    assert!(
        rendered.contains("Do not retry automatically"),
        "{rendered}"
    );
}

#[tokio::test(start_paused = true)]
async fn connector_call_write_stall_before_flush_reports_control_request_not_sent() {
    let (stream, _daemon) = tokio::io::duplex(1);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "send_document" }),
    )
    .unwrap();

    let err = client
        .send_daemon_http1_connector_call(
            stream,
            &request,
            true,
            "localhost",
            "unix-socket",
            None,
            None,
        )
        .await
        .unwrap_err();

    let typed = err.downcast_ref::<ControlRequestError>().unwrap();
    assert_eq!(typed.kind, ControlRequestFailureKind::RequestNotSent);
    assert!(typed.has_code(CONTROL_REQUEST_NOT_SENT_CODE));
    assert!(typed.to_string().contains("control_request_not_sent"));
}

#[tokio::test(start_paused = true)]
async fn connector_call_write_broken_pipe_before_flush_reports_control_request_not_sent() {
    let (stream, daemon) = tokio::io::duplex(1);
    drop(daemon);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "send_document" }),
    )
    .unwrap();

    let err = client
        .send_daemon_http1_connector_call(
            stream,
            &request,
            true,
            "localhost",
            "unix-socket",
            None,
            None,
        )
        .await
        .unwrap_err();

    let typed = err.downcast_ref::<ControlRequestError>().unwrap();
    assert_eq!(typed.kind, ControlRequestFailureKind::RequestNotSent);
    assert!(typed.has_code(CONTROL_REQUEST_NOT_SENT_CODE));
}

#[tokio::test(start_paused = true)]
async fn connector_call_post_write_eof_and_truncated_bodies_report_result_unknown() {
    for (label, partial_response) in [
        ("immediate eof", b"".as_slice()),
        ("partial headers", b"HTTP/1.1 200 OK\r\n".as_slice()),
        (
            "truncated content-length",
            b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\n\r\n{\"ok\":tr".as_slice(),
        ),
        (
            "truncated chunked",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n{\"ok\":".as_slice(),
        ),
    ] {
        let (stream, mut daemon) = tokio::io::duplex(512);
        let client =
            LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
        let request = RequestSpec::post_json(
            "/api/control/agents/agent/connectors/demo/tools/call",
            &serde_json::json!({ "tool_name": "send_document" }),
        )
        .unwrap();

        let (result, ()) = tokio::join!(
            client.send_daemon_http1_connector_call(
                stream,
                &request,
                true,
                "localhost",
                "unix-socket",
                None,
                None,
            ),
            async {
                let _ = read_full_http_request(&mut daemon).await;
                if !partial_response.is_empty() {
                    daemon.write_all(partial_response).await.unwrap();
                }
                daemon.shutdown().await.unwrap();
            }
        );

        let err = result.unwrap_err();
        let typed = err
            .downcast_ref::<ControlRequestError>()
            .unwrap_or_else(|| panic!("{label}: expected ControlRequestError, got {err:#}"));
        assert_eq!(
            typed.kind,
            ControlRequestFailureKind::ConnectorCallResultUnknown,
            "{label}"
        );
        assert!(
            typed.to_string().contains("Do not retry automatically"),
            "{label}: {typed}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn connector_call_body_stall_after_headers_reports_result_unknown() {
    let (stream, mut daemon) = tokio::io::duplex(512);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "send_document" }),
    )
    .unwrap();

    let server = tokio::spawn(async move {
        let _ = read_full_http_request(&mut daemon).await;
        daemon
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0u8; 8];
        let _ = daemon.read(&mut buf).await;
    });

    let err = client
        .send_daemon_http1_connector_call(
            stream,
            &request,
            true,
            "localhost",
            "unix-socket",
            None,
            None,
        )
        .await
        .unwrap_err();
    server.await.unwrap();

    let typed = err.downcast_ref::<ControlRequestError>().unwrap();
    assert_eq!(
        typed.kind,
        ControlRequestFailureKind::ConnectorCallResultUnknown
    );
    assert!(typed.has_code(CONNECTOR_CALL_RESULT_UNKNOWN_CODE));
}

#[tokio::test]
async fn connector_call_rejects_zero_timeout_and_connect_refused_as_not_sent() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = listener.local_addr().unwrap();
    drop(listener);

    let client = LocalClient::new(local_config(closed_addr.to_string(), PathBuf::new())).unwrap();

    let zero_err = client
        .post_connector_call_json::<_, Value>(
            "/control/agents/agent/connectors/demo/tools/call",
            &serde_json::json!({ "tool_name": "ping" }),
            Some(Duration::ZERO),
        )
        .await
        .unwrap_err();
    let zero_typed = zero_err.downcast_ref::<ControlRequestError>().unwrap();
    assert!(zero_typed.has_code(CONTROL_REQUEST_NOT_SENT_CODE));

    let refused_err = client
        .post_connector_call_json::<_, Value>(
            "/control/agents/agent/connectors/demo/tools/call",
            &serde_json::json!({ "tool_name": "ping" }),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap_err();
    let refused_typed = refused_err.downcast_ref::<ControlRequestError>().unwrap();
    assert!(refused_typed.has_code(CONTROL_REQUEST_NOT_SENT_CODE));
}

#[tokio::test(start_paused = true)]
async fn connector_call_wait_policy_does_not_alter_ordinary_control_10s_timeout() {
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let call_req = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "slow" }),
    )
    .unwrap();
    let (stream1, mut daemon1) = tokio::io::duplex(512);
    let (res1, ()) = tokio::join!(
        client.send_daemon_http1_connector_call(
            stream1,
            &call_req,
            true,
            "localhost",
            "unix-socket",
            Some(Duration::from_secs(20)),
            Some(tokio::time::Instant::now() + Duration::from_secs(20)),
        ),
        async {
            let _ = read_full_http_request(&mut daemon1).await;
            tokio::time::sleep(Duration::from_secs(12)).await;
            daemon1
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
            daemon1.shutdown().await.unwrap();
        }
    );
    assert_eq!(res1.unwrap().0, b"{}");

    // Subsequent ordinary control request on the same client still times out at 10s.
    let (stream2, mut daemon2) = tokio::io::duplex(512);
    let ordinary_req = RequestSpec::get("/api/control/runtime/status");
    let server2 = tokio::spawn(async move {
        let _ = read_full_http_request(&mut daemon2).await;
        let mut buf = [0u8; 8];
        let _ = daemon2.read(&mut buf).await;
    });
    let err = client
        .send_daemon_http1(
            stream2,
            &ordinary_req,
            true,
            "localhost",
            "unix-socket",
            ResponseStart::ReadIdleTimeout,
        )
        .await
        .unwrap_err();
    server2.await.unwrap();
    assert!(
        err.to_string().contains("read idle timeout after 10s"),
        "ordinary control request must retain 10s read-idle timeout, got: {err}"
    );
}

#[tokio::test(start_paused = true)]
async fn connector_call_expired_deadline_before_write_sends_zero_bytes_and_reports_not_sent() {
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request = RequestSpec::post_json(
        "/api/control/agents/agent/connectors/demo/tools/call",
        &serde_json::json!({ "tool_name": "send_document" }),
    )
    .unwrap();

    // Advance paused clock so we can construct both strictly-past and equal deadlines.
    tokio::time::advance(Duration::from_millis(50)).await;
    let now = tokio::time::Instant::now();
    for (label, expired_deadline) in [
        ("past deadline", now - Duration::from_millis(1)),
        ("zero-remaining deadline", now),
    ] {
        let (stream, mut daemon) = tokio::io::duplex(4096);
        let err = client
            .send_daemon_http1_connector_call(
                stream,
                &request,
                true,
                "localhost",
                "unix-socket",
                Some(Duration::from_millis(10)),
                Some(expired_deadline),
            )
            .await
            .unwrap_err();
        let typed = err
            .downcast_ref::<ControlRequestError>()
            .unwrap_or_else(|| panic!("{label}: expected ControlRequestError, got {err:#}"));
        assert_eq!(
            typed.kind,
            ControlRequestFailureKind::RequestNotSent,
            "{label}"
        );
        assert!(typed.has_code(CONTROL_REQUEST_NOT_SENT_CODE), "{label}");

        let mut received = Vec::new();
        daemon.read_to_end(&mut received).await.unwrap();
        assert!(
            received.is_empty(),
            "{label}: expired deadline must write zero bytes, got {} bytes",
            received.len()
        );
    }
}
