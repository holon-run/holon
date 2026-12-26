use anyhow::Result;
use holon_client::{ConnectionConfig, LocalClient, LocalHttpError};
use tokio::net::TcpListener;

#[cfg(unix)]
use holon_client::EventStreamRequest;
#[cfg(unix)]
use holon_domain::RuntimeErrorDomain;
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use tempfile::tempdir;
#[cfg(unix)]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
};

#[tokio::test(flavor = "multi_thread")]
async fn github_rate_limit_envelope_decodes_and_displays_recovery_guidance() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().route(
        "/api/skills/catalog/add",
        axum::routing::post(|| async {
            (
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                axum::Json(serde_json::json!({
                    "ok": false,
                    "error": "GitHub API rate limit exceeded",
                    "code": "remote_skill_rate_limited",
                    "hint": "Wait 17 seconds before retrying.",
                    "domain": "http",
                    "retryable": true,
                    "upstream_status": 403,
                    "retry_after_seconds": 17
                })),
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let config = ConnectionConfig {
        home_dir: Default::default(),
        default_agent_id: "default".into(),
        socket_path: Default::default(),
        control_token: None,
        http_addr: address.to_string(),
    };
    let client = LocalClient::remote(config, format!("http://{address}"), "test-token")?;
    let result: Result<serde_json::Value> = client
        .post_json(
            "/skills/catalog/add",
            &serde_json::json!({"source": "owner/repo", "remote": true}),
        )
        .await;
    server.abort();
    let error = result.expect_err("rate limits must not decode as success");
    let wire_error = error.downcast_ref::<LocalHttpError>().unwrap();
    assert_eq!(wire_error.status_code, 429);
    assert!(wire_error.has_code("remote_skill_rate_limited"));
    assert_eq!(wire_error.retryable, Some(true));
    assert_eq!(
        wire_error.hint.as_deref(),
        Some("Wait 17 seconds before retrying.")
    );
    let displayed = wire_error.to_string();
    assert!(displayed.contains("GitHub API rate limit"));
    assert!(displayed.contains("[remote_skill_rate_limited]"));
    assert!(displayed.contains("Hint: Wait 17 seconds before retrying."));
    Ok(())
}

/// The server's 409 `conversation_reset_required` envelope, including the
/// top-level extensions sent beside the fixed envelope fields.
fn conversation_reset_required_body() -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "error": "conversation reset is required",
        "code": "conversation_reset_required",
        "hint": "restart from a fresh conversation snapshot",
        "domain": "conflict",
        "retryable": false,
        "correlation": {"message_id": "msg_1", "turn_id": "turn_1"},
        "context": {"conversation_id": "conv-1"},
        "reason": "retention_gap",
        "requested_seq": 41,
        "oldest_retained_seq": 7,
    })
}

/// Assert the top-level extensions reached the error object next to the fixed
/// envelope fields they were sent with.
fn assert_reset_required_extensions(http: &LocalHttpError) {
    assert_eq!(http.status_code, 409);
    assert!(http.has_code("conversation_reset_required"));
    assert_eq!(
        http.context.get("conversation_id").map(String::as_str),
        Some("conv-1")
    );
    assert_eq!(
        serde_json::to_value(&http.extensions).unwrap(),
        serde_json::json!({
            "reason": "retention_gap",
            "requested_seq": 41,
            "oldest_retained_seq": 7,
        })
    );
}

/// Extract the decoded HTTP error from a failed client request.
fn decoded_http_error(result: Result<serde_json::Value>) -> Result<LocalHttpError> {
    let error = match result {
        Ok(_) => anyhow::bail!("a non-2xx response must be returned as an error"),
        Err(error) => error,
    };
    error
        .downcast_ref::<LocalHttpError>()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("expected a decoded HTTP error, got {error:#}"))
}

/// Send one client request over HTTP and return the decoded error.
async fn request_error_over_http(body: &serde_json::Value) -> Result<LocalHttpError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let body = body.clone();
    let app = axum::Router::new().route(
        "/api/agents/default/events",
        axum::routing::get(move || {
            let body = body.clone();
            async move { (axum::http::StatusCode::CONFLICT, axum::Json(body)) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let config = ConnectionConfig {
        home_dir: Default::default(),
        default_agent_id: "default".into(),
        socket_path: Default::default(),
        control_token: None,
        http_addr: address.to_string(),
    };
    let result: Result<serde_json::Value> = LocalClient::new(config)?
        .get_json("/agents/default/events")
        .await;
    server.abort();
    decoded_http_error(result)
}

#[tokio::test(flavor = "multi_thread")]
async fn local_client_http_request_surfaces_error_envelope_extensions() -> Result<()> {
    let http = request_error_over_http(&conversation_reset_required_body()).await?;
    assert_reset_required_extensions(&http);
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_client_unix_failure_does_not_retry_over_http() -> Result<()> {
    let socket_dir = tempdir()?;
    let socket_path = socket_dir.path().join("holon.sock");
    let unix_listener = UnixListener::bind(&socket_path)?;
    let http_listener = TcpListener::bind("127.0.0.1:0").await?;

    let config = ConnectionConfig {
        home_dir: socket_dir.path().to_path_buf(),
        default_agent_id: "default".into(),
        socket_path,
        control_token: None,
        http_addr: http_listener.local_addr()?.to_string(),
    };

    let unix_server = tokio::spawn(async move {
        let (stream, _) = unix_listener.accept().await?;
        drop(stream);
        Ok::<_, anyhow::Error>(())
    });
    let mut http_server = tokio::spawn(async move {
        let (mut stream, _) = http_listener.accept().await?;
        let mut request = [0_u8; 2048];
        let _ = stream.read(&mut request).await?;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n[]",
            )
            .await?;
        Ok::<_, anyhow::Error>(())
    });

    let error = LocalClient::new(config)?
        .list_agent_entries()
        .await
        .expect_err("unix transport failure must be returned");
    unix_server.await??;

    assert!(
        !error.to_string().contains("HTTP fallback"),
        "original unix error should not be wrapped as an HTTP fallback failure: {error:#}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut http_server)
            .await
            .is_err(),
        "unix request failure must not connect to the configured HTTP transport"
    );
    http_server.abort();
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_client_unix_event_stream_failure_does_not_retry_over_http() -> Result<()> {
    let socket_dir = tempdir()?;
    let socket_path = socket_dir.path().join("holon.sock");
    let unix_listener = UnixListener::bind(&socket_path)?;
    let http_listener = TcpListener::bind("127.0.0.1:0").await?;

    let config = ConnectionConfig {
        home_dir: socket_dir.path().to_path_buf(),
        default_agent_id: "default".into(),
        socket_path,
        control_token: None,
        http_addr: http_listener.local_addr()?.to_string(),
    };

    let unix_server = tokio::spawn(async move {
        let (stream, _) = unix_listener.accept().await?;
        drop(stream);
        Ok::<_, anyhow::Error>(())
    });
    let mut http_server = tokio::spawn(async move {
        let (mut stream, _) = http_listener.accept().await?;
        let mut request = [0_u8; 2048];
        let _ = stream.read(&mut request).await?;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            )
            .await?;
        Ok::<_, anyhow::Error>(())
    });

    let error = match LocalClient::new(config)?
        .stream_agent_events("default", EventStreamRequest::default())
        .await
    {
        Ok(_) => anyhow::bail!("unix event stream failure must be returned"),
        Err(error) => error,
    };
    unix_server.await??;

    assert!(
        !error.to_string().contains("HTTP fallback"),
        "original unix event stream error should be preserved: {error:#}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut http_server)
            .await
            .is_err(),
        "unix event stream failure must not connect to the configured HTTP transport"
    );
    http_server.abort();
    Ok(())
}

#[cfg(unix)]
/// Serve one event-stream request over a unix socket. With `close` unset the
/// server keeps the keep-alive connection open until the task is aborted, so
/// only response framing can end the body.
fn spawn_unix_event_stream_server(
    listener: UnixListener,
    response: String,
    close: bool,
) -> tokio::task::JoinHandle<Result<()>> {
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut request = [0_u8; 2048];
        let _ = stream.read(&mut request).await?;
        stream.write_all(response.as_bytes()).await?;
        stream.flush().await?;
        if !close {
            std::future::pending::<()>().await;
        }
        Ok(())
    })
}

#[cfg(unix)]
fn unix_event_stream_config(socket_dir: &tempfile::TempDir) -> Result<ConnectionConfig> {
    Ok(ConnectionConfig {
        home_dir: socket_dir.path().to_path_buf(),
        default_agent_id: "default".into(),
        socket_path: socket_dir.path().join("holon.sock"),
        control_token: None,
        http_addr: "127.0.0.1:9".into(),
    })
}

#[cfg(unix)]
fn chunked_response(head: &str, chunks: &[&str]) -> String {
    let mut response = String::from(head);
    for chunk in chunks {
        response.push_str(&format!("{:x}\r\n{chunk}\r\n", chunk.len()));
    }
    response.push_str("0\r\n\r\n");
    response
}

#[cfg(unix)]
/// Send one client request over the unix socket and return the decoded error.
async fn request_error_over_unix(body: &serde_json::Value) -> Result<LocalHttpError> {
    let socket_dir = tempdir()?;
    let listener = UnixListener::bind(socket_dir.path().join("holon.sock"))?;
    let body = serde_json::to_string(body)?;
    let response = format!(
        "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut request = [0_u8; 2048];
        let _ = stream.read(&mut request).await?;
        stream.write_all(response.as_bytes()).await?;
        stream.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    });

    let result: Result<serde_json::Value> =
        LocalClient::new(unix_event_stream_config(&socket_dir)?)?
            .get_json("/agents/default/events")
            .await;
    server.await??;
    decoded_http_error(result)
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_client_http_and_unix_requests_surface_equal_error_extensions() -> Result<()> {
    let body = conversation_reset_required_body();
    let http = request_error_over_http(&body).await?;
    let unix = request_error_over_unix(&body).await?;
    assert_reset_required_extensions(&http);
    assert_reset_required_extensions(&unix);
    assert_eq!(http.extensions, unix.extensions);
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_client_unix_event_stream_decodes_content_length_error_on_keep_alive() -> Result<()> {
    let socket_dir = tempdir()?;
    let listener = UnixListener::bind(socket_dir.path().join("holon.sock"))?;
    let body = conversation_reset_required_body();
    let body = serde_json::to_string(&body)?;
    let response = format!(
        "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
        body.len()
    );
    let server = spawn_unix_event_stream_server(listener, response, false);

    let started = std::time::Instant::now();
    let error = LocalClient::new(unix_event_stream_config(&socket_dir)?)?
        .stream_agent_events("default", EventStreamRequest::default())
        .await
        .err()
        .expect("a 409 event stream response must be returned as an error");
    server.abort();

    let http = error
        .downcast_ref::<LocalHttpError>()
        .ok_or_else(|| anyhow::anyhow!("expected a decoded HTTP error, got {error:#}"))?;
    assert_eq!(http.status_code, 409);
    assert!(http.has_code("conversation_reset_required"));
    assert_eq!(
        http.hint.as_deref(),
        Some("restart from a fresh conversation snapshot")
    );
    assert_eq!(http.domain, Some(RuntimeErrorDomain::Conflict));
    assert_eq!(http.retryable, Some(false));
    assert_eq!(http.correlation.message_id.as_deref(), Some("msg_1"));
    assert_eq!(http.correlation.turn_id.as_deref(), Some("turn_1"));
    assert!(http.message.contains("conversation reset is required"));
    assert_eq!(
        http.context.get("conversation_id").map(String::as_str),
        Some("conv-1")
    );
    assert_reset_required_extensions(http);
    assert!(
        started.elapsed() < holon_client::TUI_LOCAL_NETWORK_POLICY.connect_timeout,
        "the error must not wait for the stream open timeout"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_client_unix_event_stream_decodes_chunked_error_on_keep_alive() -> Result<()> {
    let socket_dir = tempdir()?;
    let listener = UnixListener::bind(socket_dir.path().join("holon.sock"))?;
    let body = r#"{"ok":false,"error":"conversation cursor is malformed","code":"conversation_cursor_malformed"}"#;
    let (first, second) = body.split_at(body.len() / 2);
    let response = chunked_response(
        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n",
        &[first, second],
    );
    let server = spawn_unix_event_stream_server(listener, response, false);

    let error = LocalClient::new(unix_event_stream_config(&socket_dir)?)?
        .stream_agent_events("default", EventStreamRequest::default())
        .await
        .err()
        .expect("a 400 event stream response must be returned as an error");
    server.abort();

    let http = error
        .downcast_ref::<LocalHttpError>()
        .ok_or_else(|| anyhow::anyhow!("expected a decoded HTTP error, got {error:#}"))?;
    assert_eq!(http.status_code, 400);
    assert!(http.has_code("conversation_cursor_malformed"));
    assert!(http.message.contains("conversation cursor is malformed"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_client_unix_event_stream_decodes_unframed_error_at_connection_close() -> Result<()> {
    let socket_dir = tempdir()?;
    let listener = UnixListener::bind(socket_dir.path().join("holon.sock"))?;
    let response = "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"ok\":false,\"error\":\"boom\",\"code\":\"internal_error\"}".to_string();
    let server = spawn_unix_event_stream_server(listener, response, true);

    let error = LocalClient::new(unix_event_stream_config(&socket_dir)?)?
        .stream_agent_events("default", EventStreamRequest::default())
        .await
        .err()
        .expect("a 500 event stream response must be returned as an error");
    server.await??;

    let http = error
        .downcast_ref::<LocalHttpError>()
        .ok_or_else(|| anyhow::anyhow!("expected a decoded HTTP error, got {error:#}"))?;
    assert_eq!(http.status_code, 500);
    assert!(http.has_code("internal_error"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_client_unix_event_stream_success_reads_chunked_events() -> Result<()> {
    let socket_dir = tempdir()?;
    let listener = UnixListener::bind(socket_dir.path().join("holon.sock"))?;
    let frame = "data: {\"type\":\"message\",\"id\":\"m1\"}\n\n";
    let response = chunked_response(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n",
        &[frame],
    );
    let server = spawn_unix_event_stream_server(listener, response, false);

    let mut stream = LocalClient::new(unix_event_stream_config(&socket_dir)?)?
        .stream_read_path("/agents/default/conversation/stream")
        .await?;
    let event = tokio::time::timeout(Duration::from_secs(5), stream.next_json()).await??;
    server.abort();

    assert_eq!(event["type"], "message");
    assert_eq!(event["id"], "m1");
    Ok(())
}

#[cfg(unix)]
/// A body-less `DELETE` must not leave bytes that a handler skipping the body
/// would never read.
#[tokio::test]
async fn delete_control_sends_no_request_body_over_unix() -> Result<()> {
    let socket_dir = tempdir()?;
    let listener = UnixListener::bind(socket_dir.path().join("holon.sock"))?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        let body = "{\"ok\":true}";
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await?;
        // Bytes after the head would be an unwanted request body.
        let mut extra = [0_u8; 16];
        let trailing =
            tokio::time::timeout(Duration::from_millis(200), stream.read(&mut extra)).await;
        Ok::<_, std::io::Error>((request, trailing))
    });

    let response: serde_json::Value = LocalClient::new(unix_event_stream_config(&socket_dir)?)?
        .delete_control("/control/agents/default/inbox/subscriptions/mcp:abc123")
        .await?;
    assert_eq!(response, serde_json::json!({"ok": true}));
    let (request, trailing) = server.await??;
    let request = String::from_utf8(request)?;
    let (head, body) = request
        .split_once("\r\n\r\n")
        .expect("request head terminator");
    assert!(
        head.starts_with(
            "DELETE /api/control/agents/default/inbox/subscriptions/mcp:abc123 HTTP/1.1\r\n"
        ),
        "{head}"
    );
    // A zero length is a framing header wherever it sits in the head; no body
    // bytes follow the head.
    let content_length = head
        .split("\r\n")
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.trim());
    assert_eq!(content_length, Some("0"), "{head}");
    assert!(
        !head.to_ascii_lowercase().contains("content-type"),
        "{head}"
    );
    assert!(body.is_empty(), "{body:?}");
    // A client that closes its side once it has the response shows up as EOF,
    // which only comes after every byte it sent, so either outcome is fine.
    match trailing {
        Ok(Ok(0)) | Err(_) => {}
        other => panic!("unexpected request body bytes: {other:?}"),
    }
    Ok(())
}
