use super::*;
use crate::provider::transports::{HttpTimeouts, HTTP_TIMEOUTS_OVERRIDE};
use std::time::Duration;

#[tokio::test]
async fn phase_timeout_oauth_clients_do_not_inherit_inference_connect_budget() {
    for total in [None, Some(Duration::from_millis(120))] {
        let timeouts = HttpTimeouts {
            connect: Duration::from_millis(50),
            request: Duration::from_millis(500),
            text_headers: Duration::from_millis(100),
            body: Duration::from_millis(500),
            idle: Duration::from_millis(500),
            total,
        };
        HTTP_TIMEOUTS_OVERRIDE
            .scope(timeouts, async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("https://{}", listener.local_addr().unwrap());
                let server = tokio::spawn(async move {
                    let mut connections = Vec::new();
                    loop {
                        let (socket, _) = listener.accept().await.unwrap();
                        connections.push(socket); // Accept TCP, but never complete TLS.
                    }
                });
                let home = tempfile::tempdir().unwrap();
                let codex = OpenAiCodexProvider::from_runtime_config(
                &test_openai_codex_config(Some(json!({
                    "tokens":{"access_token":"test","refresh_token":"test","account_id":"acct_test"}
                }).to_string())),
                "gpt-5.4", 1024, home.path(), true, env!("CARGO_PKG_VERSION")).unwrap();
                let oauth = OpenAiProvider::from_runtime_config(
                    &test_xai_oauth_config(json!({"access_token":"test"}).to_string()),
                    "grok-test",
                    1024,
                    home.path(),
                    env!("CARGO_PKG_VERSION"),
                )
                .unwrap();
                for (client, inference) in [
                    (codex.http.initial_client(), true),
                    (codex.oauth_client.clone(), false),
                    (oauth.http.initial_client(), true),
                    (oauth.auth.client.clone(), false),
                ] {
                    let result =
                        tokio::time::timeout(Duration::from_millis(300), client.get(&url).send())
                            .await;
                    if inference || total.is_some() {
                        let error = result.expect("client deadline must fire").unwrap_err();
                        assert!(error.is_timeout(), "{error:?}");
                        if inference {
                            assert!(error.is_connect(), "{error:?}");
                        }
                    } else {
                        assert!(
                            result.is_err(),
                            "OAuth must retain its previous unbounded connect budget"
                        );
                    }
                }
                server.abort();
            })
            .await;
    }
}

#[tokio::test]
async fn provider_file_timeouts_do_not_bleed_into_oauth_refresh_client() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut connections = Vec::new();
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            connections.push(socket); // Accept TCP, never finish TLS.
        }
    });
    let home = tempfile::tempdir().unwrap();
    let mut cfg = test_xai_oauth_config(json!({"access_token": "test"}).to_string());
    cfg.timeouts = holon_domain::model_values::ProviderTimeoutsConfig {
        connect_secs: Some(1),
        total_secs: Some(1),
        ..Default::default()
    };
    let oauth = OpenAiProvider::from_runtime_config(
        &cfg,
        "grok-test",
        1024,
        home.path(),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();
    // OAuth refresh client must ignore provider file connect_secs/total_secs.
    let oauth_result = tokio::time::timeout(
        Duration::from_millis(1200),
        oauth.auth.client.get(&url).send(),
    )
    .await;
    assert!(
        oauth_result.is_err(),
        "OAuth client must not inherit provider file connect/total budgets"
    );
    server.abort();
}
