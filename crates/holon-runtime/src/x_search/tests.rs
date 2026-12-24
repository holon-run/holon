use super::*;
use crate::config::{
    AnthropicContextManagementConfig, CredentialKind, CredentialSource, ProviderAuthConfig,
    ProviderEndpointId, ProviderId, ProviderRuntimeConfig, ProviderTransportKind,
};
use crate::tool::error::tool_error_from_anyhow;
use tokio::{io::AsyncReadExt, io::AsyncWriteExt, net::TcpListener};

fn xai_oauth_config(base_url: String, credential: String) -> XSearchRuntimeConfig {
    let xai = ProviderId::parse("xai").unwrap();
    XSearchRuntimeConfig {
        provider: ProviderRuntimeConfig {
            timeouts: Default::default(),
            headers: Default::default(),
            id: xai.clone(),
            route_provider: xai,
            route_endpoint: ProviderEndpointId::default_endpoint(),
            transport: ProviderTransportKind::OpenAiResponses,
            base_url,
            auth: ProviderAuthConfig {
                source: CredentialSource::AuthProfile,
                kind: CredentialKind::OAuth,
                env: None,
                profile: Some("xai".into()),
                external: None,
                client_id: None,
            },
            credential: Some(credential),
            credential_store_path: None,
            codex_home: None,
            originator: None,
            reasoning_effort: Some("medium".into()),
            context_management: AnthropicContextManagementConfig::default(),
            builtin_web_search: None,
        },
        model: "grok-test".into(),
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn request_uses_only_x_search_and_disables_storage() {
    let body = build_request_body(
        &XSearchRequest {
            query: "Holon updates".into(),
            allowed_x_handles: vec!["holon_run".into()],
            excluded_x_handles: vec![],
            from_date: Some("2026-07-01".into()),
            to_date: None,
        },
        "grok-4.3",
    );

    assert_eq!(body["model"], "grok-4.3");
    assert_eq!(body["input"], "Holon updates");
    assert_eq!(body["store"], false);
    let instructions = body["instructions"].as_str().unwrap();
    assert!(instructions.contains("x_search"));
    assert_eq!(body["tools"][0]["type"], "x_search");
    assert_eq!(body["tools"][0]["allowed_x_handles"][0], "holon_run");
    assert_eq!(body["tools"][0]["from_date"], "2026-07-01");
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
}

#[test]
fn request_wraps_keyword_queries_with_search_intent_instructions() {
    let body = build_request_body(
        &XSearchRequest {
            query: "Holon AI assistant".into(),
            allowed_x_handles: Vec::new(),
            excluded_x_handles: Vec::new(),
            from_date: None,
            to_date: None,
        },
        "grok-4.3",
    );

    assert_eq!(body["input"], "Holon AI assistant");
    let instructions = body["instructions"].as_str().unwrap();
    assert!(instructions.contains("x_search"));
    assert!(instructions.to_lowercase().contains("for every request"));
}

#[test]
fn search_trigger_detection_ignores_reasoning_only_items() {
    let citation = XSearchCitation {
        url: "https://x.com/a/status/1".into(),
        title: None,
        start_index: None,
        end_index: None,
    };
    assert!(search_was_triggered(&[citation], &BTreeMap::new()));

    let reasoning_only = BTreeMap::from([("reasoning".to_string(), 1)]);
    assert!(!search_was_triggered(&[], &reasoning_only));

    let with_tool_call = BTreeMap::from([
        ("reasoning".to_string(), 1),
        ("custom_tool_call".to_string(), 1),
    ]);
    assert!(search_was_triggered(&[], &with_tool_call));
}

#[test]
fn diagnostics_flag_serializes_only_when_search_did_not_run() {
    let triggered = serde_json::to_value(XSearchDiagnostics {
        provider_request_id: None,
        latency_ms: 10,
        hosted_item_types: BTreeMap::from([("custom_tool_call".to_string(), 1)]),
        search_not_triggered: None,
    })
    .unwrap();
    assert!(triggered.get("search_not_triggered").is_none());

    let not_triggered = serde_json::to_value(XSearchDiagnostics {
        provider_request_id: None,
        latency_ms: 10,
        hosted_item_types: BTreeMap::from([("reasoning".to_string(), 1)]),
        search_not_triggered: Some(true),
    })
    .unwrap();
    assert_eq!(not_triggered["search_not_triggered"], json!(true));
}

#[test]
fn response_extracts_text_and_deduplicates_citations() {
    let response = json!({
        "output": [
            {"type": "x_search_call", "id": "search_1", "status": "completed"},
            {"type": "x_keyword_search", "arguments": {"query": "internal"}},
            {
                "type": "message",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": "Result",
                    "annotations": [
                        {"type": "url_citation", "url": "https://x.com/a/status/1", "title": "A", "start_index": 0, "end_index": 6},
                        {"type": "url_citation", "url": "https://x.com/a/status/1", "title": "A duplicate"}
                    ]
                }]
            }
        ]
    });

    let (text, citations, diagnostics) = parse_response(&response).unwrap();
    assert_eq!(text, "Result");
    assert_eq!(citations.len(), 1);
    assert_eq!(citations[0].url, "https://x.com/a/status/1");
    assert_eq!(diagnostics.get("x_search_call"), Some(&1));
    assert_eq!(diagnostics.get("x_keyword_search"), Some(&1));
}

#[test]
fn response_requires_final_text() {
    let error = parse_response(&json!({
        "output": [{"type": "x_search_call", "status": "completed"}]
    }))
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("did not contain final output text"));
}

#[tokio::test]
async fn search_lowers_xai_oauth_profile_to_access_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = vec![0; 8192];
        let size = stream.read(&mut request).await.unwrap();
        let request = String::from_utf8_lossy(&request[..size]);
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer oauth-access-token\r\n"),
            "request did not contain the OAuth access token: {request}"
        );
        assert!(!request.contains("\"access_token\""));

        let body = json!({
            "output": [{
                "type": "message",
                "content": [{
                    "type": "output_text",
                    "text": "OAuth search result",
                    "annotations": []
                }]
            }]
        })
        .to_string();
        let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    let credential = json!({
        "tokens": {
            "access_token": "oauth-access-token",
            "refresh_token": "refresh-token"
        }
    })
    .to_string();
    let config = xai_oauth_config(format!("http://{address}"), credential);

    let response = search(
        XSearchRequest {
            query: "Holon OAuth".into(),
            allowed_x_handles: Vec::new(),
            excluded_x_handles: Vec::new(),
            from_date: None,
            to_date: None,
        },
        &config,
    )
    .await
    .unwrap();

    server.await.unwrap();
    assert_eq!(response.text, "OAuth search result");
}

#[tokio::test]
async fn search_does_not_refresh_oauth_profile_on_forbidden() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = vec![0; 8192];
        let read = stream.read(&mut request).await.unwrap();
        assert!(read > 0);

        let body = json!({"error": {"message": "insufficient scope"}}).to_string();
        let response = format!(
                "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    let credential = json!({
        "tokens": {
            "access_token": "oauth-access-token",
            "refresh_token": "refresh-token"
        }
    })
    .to_string();
    let config = xai_oauth_config(format!("http://{address}"), credential);

    let error = search(
        XSearchRequest {
            query: "Holon OAuth".into(),
            allowed_x_handles: Vec::new(),
            excluded_x_handles: Vec::new(),
            from_date: None,
            to_date: None,
        },
        &config,
    )
    .await
    .unwrap_err();

    server.await.unwrap();
    assert_eq!(
        error.to_string(),
        "x_search provider returned HTTP 403: insufficient scope"
    );
}

#[tokio::test]
async fn search_maps_http_402_to_payment_required() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = vec![0; 8192];
        let read = stream.read(&mut request).await.unwrap();
        assert!(read > 0);

        // xAI 402 bodies carry no /error/message or message field.
        let body = json!({"error": {"type": "insufficient_quota"}}).to_string();
        let response = format!(
                "HTTP/1.1 402 Payment Required\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    let credential = json!({
        "tokens": {
            "access_token": "oauth-access-token",
            "refresh_token": "refresh-token"
        }
    })
    .to_string();
    let config = xai_oauth_config(format!("http://{address}"), credential);

    let error = search(
        XSearchRequest {
            query: "Holon XSearch".into(),
            allowed_x_handles: Vec::new(),
            excluded_x_handles: Vec::new(),
            from_date: None,
            to_date: None,
        },
        &config,
    )
    .await
    .unwrap_err();

    server.await.unwrap();
    let tool_error = tool_error_from_anyhow(&error);
    assert_eq!(tool_error.kind, "payment_required");
    assert!(tool_error.message.contains("HTTP 402"));
    assert!(tool_error.message.contains("Payment Required"));
    assert!(!tool_error.message.contains("unknown provider error"));
    assert!(!tool_error.retryable);
    assert!(tool_error
        .recovery_hint
        .as_deref()
        .is_some_and(|hint| hint.contains("billing")));
}
