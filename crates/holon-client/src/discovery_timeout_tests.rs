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

#[tokio::test(start_paused = true)]
async fn discovery_allows_first_byte_after_normal_idle_deadline() {
    let (mut client, mut daemon) = tokio::io::duplex(128);
    let policy = TUI_LOCAL_NETWORK_POLICY;
    let (result, ()) = tokio::join!(
        read_daemon_response(
            &mut client,
            "/api/control/connectors",
            "test",
            policy,
            ResponseStart::WaitForDiscovery,
        ),
        async {
            tokio::time::sleep(policy.read_idle_timeout + Duration::from_secs(5)).await;
            daemon
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await
                .unwrap();
            daemon.shutdown().await.unwrap();
        }
    );
    assert_eq!(parse_http_response(&result.unwrap()).unwrap().body, b"{}");
}

#[tokio::test(start_paused = true)]
async fn discovery_still_times_out_when_the_response_body_stalls() {
    let (mut client, mut daemon) = tokio::io::duplex(128);
    daemon
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n")
        .await
        .unwrap();
    let error = read_daemon_response(
        &mut client,
        "/api/control/connectors",
        "test",
        TUI_LOCAL_NETWORK_POLICY,
        ResponseStart::WaitForDiscovery,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("read idle timeout"));
}

#[tokio::test(start_paused = true)]
async fn ordinary_daemon_request_still_times_out_waiting_for_the_first_byte() {
    let (mut client, _daemon) = tokio::io::duplex(128);
    let error = read_daemon_response(
        &mut client,
        "/api/control/connectors",
        "test",
        TUI_LOCAL_NETWORK_POLICY,
        ResponseStart::ReadIdleTimeout,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("read idle timeout"));
}

#[tokio::test(start_paused = true)]
async fn discovery_still_times_out_when_the_request_write_stalls() {
    let (stream, _daemon) = tokio::io::duplex(1);
    let client = LocalClient::new(local_config("127.0.0.1:7878".into(), PathBuf::new())).unwrap();
    let request =
        RequestSpec::post_json("/api/control/connectors", &serde_json::json!({})).unwrap();
    let error = client
        .send_daemon_http1(
            stream,
            &request,
            true,
            "localhost",
            "test",
            ResponseStart::WaitForDiscovery,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out writing test request"));
}

#[tokio::test]
async fn shared_discovery_posts_to_the_local_tcp_fallback() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let client = LocalClient::new(local_config(addr.to_string(), PathBuf::new()))
        .unwrap()
        .with_caller_agent_id(Some("agent".into()))
        .unwrap();
    let payload = serde_json::json!({"connector_id": "weather"});
    let daemon = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line, "POST /api/control/connectors HTTP/1.1\r\n");
        let mut headers = String::new();
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        assert!(headers.contains("Authorization: Bearer test-token\r\n"));
        assert!(headers.contains(&format!("{HOLON_CALLER_AGENT_ID_HEADER}: agent\r\n")));
        let mut request_body = vec![0; serde_json::to_vec(&payload).unwrap().len()];
        stream.read_exact(&mut request_body).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&request_body).unwrap(),
            payload
        );
        stream
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .await
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.post_local_discovery_json("/control/connectors", &payload),
            daemon
        )
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), serde_json::json!({}));
}
