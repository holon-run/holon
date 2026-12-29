use super::{runtime_config_setup, RuntimeConfigReloadState, RuntimeConfigReloadStatus};
use crate::{
    config::{AppConfig, CredentialKind, CredentialSource, ProviderId},
    host::RuntimeHost,
    http::{router, AppState},
    onboarding::RuntimeSetupStatus,
    provider::StubProvider,
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

fn host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4","fallbacks":[]}}"#,
    )
    .unwrap();
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    for provider in config.providers.values_mut() {
        provider.credential = None;
        provider.codex_home = None;
    }
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap();
    (home, host)
}

#[test]
fn runtime_setup_never_ready_during_unsettled_reload() {
    let (_home, host) = host();
    let mut config = (*host.config()).clone();
    let provider = config.providers.get_mut(&ProviderId::openai()).unwrap();
    provider.auth.source = CredentialSource::None;
    provider.auth.kind = CredentialKind::None;
    assert_eq!(
        runtime_config_setup(&config, &RuntimeConfigReloadStatus::default()).status,
        RuntimeSetupStatus::Ready
    );
    for state in [
        RuntimeConfigReloadState::Applying,
        RuntimeConfigReloadState::Failed,
        RuntimeConfigReloadState::Idle,
        RuntimeConfigReloadState::Completed,
    ] {
        let reload = RuntimeConfigReloadStatus {
            requested_generation: 2,
            completed_generation: 1,
            state,
            last_error: Some("private failure /credential/path".into()),
        };
        let setup = runtime_config_setup(&config, &reload);
        assert_eq!(setup.status, RuntimeSetupStatus::Blocked);
        assert!(setup.actions.is_empty());
        assert!(!serde_json::to_string(&setup).unwrap().contains("private"));
    }
}

async fn request(host: &RuntimeHost, method: &str, body: Value) -> (StatusCode, Value) {
    let response = router(AppState::for_unix(host.clone()))
        .oneshot(
            Request::builder()
                .method(method)
                .uri("/api/control/runtime/config")
                .header("content-type", "application/json")
                .body(if method == "GET" {
                    Body::empty()
                } else {
                    Body::from(body.to_string())
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    (status, body)
}

#[tokio::test(flavor = "current_thread")]
async fn config_lock_contention_keeps_async_executor_responsive() {
    let (_home, host) = host();
    let transaction =
        crate::config::PersistedConfigTransaction::begin(&host.config().config_file_path).unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    // A watchdog releases the lock even if a regression blocks this executor.
    let holder = std::thread::spawn(move || {
        let released = wait.recv_timeout(std::time::Duration::from_secs(5)).is_ok();
        drop(transaction);
        released
    });
    let update = request(
        &host,
        "PATCH",
        json!({"updates": [
            {"key":"runtime.db_readers.ordinary_max_connections","value":8}
        ]}),
    );
    tokio::pin!(update);
    tokio::select! {
        biased;
        response = &mut update => panic!("config update finished before lock release: {response:?}"),
        _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
    }
    let signaled = release.send(()).is_ok();
    let released = holder.join().unwrap();
    assert!(
        signaled && released,
        "config lock blocked the async executor"
    );
    let (status, payload) = tokio::time::timeout(std::time::Duration::from_secs(5), update)
        .await
        .expect("config update after lock release");
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["changed"], true, "{payload}");
    assert_eq!(
        crate::config::load_persisted_config_at(&host.config().config_file_path)
            .unwrap()
            .runtime
            .db_readers
            .resolve()
            .unwrap()
            .ordinary_max_connections(),
        8
    );
}

#[tokio::test]
async fn reader_limits_api_persists_for_restart_and_keeps_effective_pools() {
    let (_home, host) = host();
    let (status, accepted) = request(
        &host,
        "PATCH",
        json!({"updates": [
            {"key":"runtime.db_readers.ordinary_max_connections","value":8},
            {"key":"runtime.db_readers.preparation_max_connections","value":2}
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(accepted["changed"], true, "{accepted}");
    for result in accepted["results"].as_array().unwrap() {
        assert_eq!(result["effect"], "accepted_requires_restart");
    }
    let generation = accepted["reload"]["requested_generation"].as_u64().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while host.config_reload_status().completed_generation < generation {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("config reload convergence");
    let path = host.config().config_file_path.clone();
    let persisted = crate::config::load_persisted_config_at(&path).unwrap();
    assert_eq!(
        persisted.runtime.db_readers.resolve().unwrap(),
        crate::runtime_db::RuntimeDbReaderConfig::new(8, 2).unwrap()
    );
    assert_eq!(host.runtime_db().reader_pool_stats_for_tests().capacity, 16);
    assert_eq!(
        host.runtime_db()
            .preparation_pool_stats_for_tests()
            .capacity,
        8
    );
    assert_eq!(
        host.config()
            .stored_config
            .runtime
            .db_readers
            .resolve()
            .unwrap(),
        crate::runtime_db::RuntimeDbReaderConfig::default()
    );
    let (_, rejected) = request(
        &host,
        "PATCH",
        json!({"updates": [
            {"key":"runtime.db_readers.ordinary_max_connections","value":64}
        ]}),
    )
    .await;
    assert_eq!(rejected["changed"], false, "{rejected}");
    assert_eq!(
        crate::config::load_persisted_config_at(&path)
            .unwrap()
            .runtime
            .db_readers,
        persisted.runtime.db_readers
    );
    let (_, unset) = request(
        &host,
        "PATCH",
        json!({"updates": [
            {"key":"runtime.db_readers.ordinary_max_connections","unset":true},
            {"key":"runtime.db_readers.preparation_max_connections","unset":true}
        ]}),
    )
    .await;
    assert_eq!(unset["changed"], true, "{unset}");
    assert!(crate::config::load_persisted_config_at(&path)
        .unwrap()
        .runtime
        .db_readers
        .is_empty());

    // Compatibility: setting only `ordinary_max_connections = 60` while omitting
    // `preparation_max_connections` resolves to `(60, 4)`, whereas explicit `60 + 8` is rejected.
    let (status_60, accepted_60) = request(
        &host,
        "PATCH",
        json!({"updates": [
            {"key":"runtime.db_readers.ordinary_max_connections","value":60}
        ]}),
    )
    .await;
    assert_eq!(status_60, StatusCode::OK);
    assert_eq!(accepted_60["changed"], true, "{accepted_60}");
    assert_eq!(
        crate::config::load_persisted_config_at(&path)
            .unwrap()
            .runtime
            .db_readers
            .resolve()
            .unwrap(),
        crate::runtime_db::RuntimeDbReaderConfig::new(60, 4).unwrap()
    );
    let (_, rejected_60_8) = request(
        &host,
        "PATCH",
        json!({"updates": [
            {"key":"runtime.db_readers.preparation_max_connections","value":8}
        ]}),
    )
    .await;
    assert_eq!(rejected_60_8["changed"], false, "{rejected_60_8}");
    let (_, reset_60) = request(
        &host,
        "PATCH",
        json!({"updates": [
            {"key":"runtime.db_readers.ordinary_max_connections","unset":true}
        ]}),
    )
    .await;
    assert_eq!(reset_60["changed"], true, "{reset_60}");
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn reader_limits_api_validates_final_batch_in_either_order() {
    let (_home, host) = host();
    let ordinary = "runtime.db_readers.ordinary_max_connections";
    let preparation = "runtime.db_readers.preparation_max_connections";
    let path = host.config().config_file_path.clone();
    for reverse in [false, true] {
        for (ordinary_value, preparation_value) in [(63, 1), (1, 63)] {
            let mut updates = vec![
                json!({"key":ordinary,"value":ordinary_value}),
                json!({"key":preparation,"value":preparation_value}),
                json!({"key":"runtime.max_tool_output_tokens","value":12345}),
            ];
            if reverse {
                updates.reverse();
            }
            let (status, accepted) = request(&host, "PATCH", json!({"updates":updates})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(accepted["changed"], true, "{accepted}");
            let persisted = crate::config::load_persisted_config_at(&path).unwrap();
            assert_eq!(
                persisted.runtime.db_readers.resolve().unwrap(),
                crate::runtime_db::RuntimeDbReaderConfig::new(ordinary_value, preparation_value)
                    .unwrap()
            );
            assert_eq!(persisted.runtime.max_tool_output_tokens, Some(12345));
            let mut updates = vec![
                json!({"key":ordinary,"unset":true}),
                json!({"key":preparation,"unset":true}),
            ];
            if reverse {
                updates.reverse();
            }
            let (_, reset) = request(&host, "PATCH", json!({"updates":updates})).await;
            assert_eq!(reset["changed"], true, "{reset}");
            assert!(crate::config::load_persisted_config_at(&path)
                .unwrap()
                .runtime
                .db_readers
                .is_empty());
        }
    }
    assert_eq!(host.runtime_db().reader_pool_stats_for_tests().capacity, 16);
    assert_eq!(
        host.runtime_db()
            .preparation_pool_stats_for_tests()
            .capacity,
        8
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn reader_limits_api_rejects_invalid_final_batches_atomically() {
    let (_home, host) = host();
    let ordinary = "runtime.db_readers.ordinary_max_connections";
    let preparation = "runtime.db_readers.preparation_max_connections";
    let path = host.config().config_file_path.clone();
    let before = std::fs::read(&path).unwrap();
    for invalid in [
        json!(0),
        json!(-1),
        json!(1.5),
        json!("bad"),
        json!(4294967296_u64),
        json!(64),
    ] {
        let (_, rejected) = request(
            &host,
            "PATCH",
            json!({"updates":[
                {"key":"runtime.max_tool_output_tokens","value":12345},
                {"key":ordinary,"value":invalid},
                {"key":preparation,"value":1}
            ]}),
        )
        .await;
        assert_eq!(rejected["changed"], false, "{rejected}");
        assert!(rejected["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|result| result["effect"] == "rejected"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    // An unset can also leave a final pair over the limit through its default.
    let (_, accepted) = request(
        &host,
        "PATCH",
        json!({"updates":[
            {"key":ordinary,"value":1}, {"key":preparation,"value":63}
        ]}),
    )
    .await;
    assert_eq!(accepted["changed"], true, "{accepted}");
    let before = std::fs::read(&path).unwrap();
    let (_, rejected) = request(
        &host,
        "PATCH",
        json!({"updates":[
            {"key":ordinary,"unset":true},
            {"key":"runtime.max_tool_output_tokens","value":12345}
        ]}),
    )
    .await;
    assert_eq!(rejected["changed"], false, "{rejected}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn runtime_setup_http_still_requires_control_authorization() {
    let (_home, host) = host();
    let mut state = AppState::for_tcp(host);
    state.require_control_token = true;
    let app = router(state);
    for method in ["GET", "PATCH"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/api/control/runtime/config")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"updates":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(body.get("setup").is_none());
    }
}

#[tokio::test]
async fn runtime_setup_http_read_and_update_follow_effective_reload() {
    let (_home, host) = host();
    let (status, initial) = request(&host, "GET", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial["setup"]["status"], "blocked");
    assert_eq!(
        initial["setup"]["actions"],
        json!(["configure_model_credential"])
    );
    assert_eq!(initial["setup"].as_object().unwrap().len(), 4);

    let (status, rejected) = request(
        &host,
        "PATCH",
        json!({"updates":[{"key":"home","value":"/private/new-home"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rejected["changed"], false);
    assert_eq!(rejected["setup"], initial["setup"]);
    assert_eq!(host.config_reload_status().requested_generation, 0);

    let (status, accepted) = request(
        &host,
        "PATCH",
        json!({"updates":[
            {"key":"providers.openai.auth.source","value":"none"},
            {"key":"providers.openai.auth.kind","value":"none"},
            {"key":"providers.openai.base_url","value":"http://127.0.0.1:11434/v1"}
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(accepted["changed"], true);
    let generation = accepted["reload"]["requested_generation"].as_u64().unwrap();
    assert!(generation > 0);
    if accepted["reload"]["state"] == "applying" {
        assert_eq!(accepted["setup"]["status"], "blocked");
        assert_eq!(accepted["setup"]["actions"], json!([]));
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let status = host.config_reload_status();
            if status.completed_generation >= generation {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("reload convergence");
    let (status, effective) = request(&host, "GET", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(effective["reload"]["state"], "completed");
    assert_eq!(effective["setup"]["status"], "ready");
    assert_eq!(effective["setup"]["actions"], json!([]));
    assert_eq!(effective["setup"]["provider"], "openai");
}

#[tokio::test]
async fn runtime_config_update_rejects_partial_auth_and_accepts_atomic_section() {
    let (home, host) = host();
    let path = home.path().join("config.json");

    // A single-key write that would leave auth invalid (issue #4725
    // order B): rejected, nothing persisted.
    let before = std::fs::read_to_string(&path).unwrap();
    let (status, rejected) = request(
        &host,
        "PATCH",
        json!({"updates":[{"key":"auth.mode","value":"oidc"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rejected["changed"], false, "{rejected}");
    let results = rejected["results"].as_array().unwrap();
    assert_eq!(results[0]["effect"], "rejected", "{rejected}");
    let reason = results[0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("OIDC configuration is required when auth mode is oidc"),
        "{reason}"
    );
    assert!(reason.contains("holon config set auth --file"), "{reason}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // The atomic whole-section write is accepted and persisted.
    let (status, accepted) = request(
        &host,
        "PATCH",
        json!({"updates":[{"key":"auth","value":{
            "mode": "oidc",
            "oidc": {
                "issuer_url": "https://auth.example.com/realms/holon",
                "client_id": "holon-client",
                "client_secret_env": "HOLON_OIDC_CLIENT_SECRET",
                "redirect_uri": "http://localhost:7878/api/auth/oidc/callback"
            }
        }}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(accepted["changed"], true, "{accepted}");
    let generation = accepted["reload"]["requested_generation"].as_u64().unwrap();
    assert!(generation > 0, "{accepted}");
    let persisted: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(persisted["auth"]["mode"], json!("oidc"));
    assert_eq!(
        persisted["auth"]["oidc"]["client_id"],
        json!("holon-client")
    );

    // The reload of the accepted candidate must converge: a persisted
    // auth section that cannot be reloaded would lock the daemon.
    await_reload_convergence(&host, generation).await;
    let (status, effective) = request(&host, "GET", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(effective["reload"]["state"], "completed");

    // An invalid whole-section candidate (local + oidc) is rejected
    // without persisting.
    let valid_before = std::fs::read_to_string(&path).unwrap();
    let (_, rejected_section) = request(
        &host,
        "PATCH",
        json!({"updates":[{"key":"auth","value":{
            "mode": "local",
            "oidc": {"issuer_url": "https://auth.example.com", "client_id": "x"}
        }}]}),
    )
    .await;
    assert_eq!(rejected_section["changed"], false, "{rejected_section}");
    assert_eq!(
        rejected_section["results"].as_array().unwrap()[0]["effect"],
        "rejected"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), valid_before);
    host.shutdown().await.unwrap();
}

// #4563: `providers.<id>.transport` declares (creates) a custom provider.

async fn await_reload_convergence(host: &RuntimeHost, generation: u64) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while host.config_reload_status().completed_generation < generation {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reload convergence");
}

fn provider_summary<'a>(effective: &'a Value, id: &str) -> Option<&'a Value> {
    effective["runtime_surface"]["providers"]
        .as_array()?
        .iter()
        .find(|provider| provider["id"] == json!(id))
}

fn rejected_reason<'a>(response: &'a Value, key: &str) -> &'a str {
    response["results"]
        .as_array()
        .expect("results array")
        .iter()
        .find(|result| result["key"] == json!(key))
        .expect("result for key")["reason"]
        .as_str()
        .expect("reason string")
}

#[tokio::test]
async fn transport_declaration_creates_and_configures_providers() {
    let (_home, host) = host();
    let config_path = host.config().config_file_path.clone();

    for (case, provider_id, updates, expected_transport, expected_base_url) in [
        (
            "custom_provider_with_discovery",
            "self-hosted-gw",
            json!([
                {"key":"providers.self-hosted-gw.transport","value":"openai_chat_completions"},
                {"key":"providers.self-hosted-gw.base_url","value":"https://gw.example/v1"},
                {"key":"providers.self-hosted-gw.discovery.kind","value":"openai_models"},
                {"key":"providers.self-hosted-gw.discovery.path","value":"/v1/models"}
            ]),
            "openai_chat_completions",
            Some("https://gw.example/v1"),
        ),
        (
            "key_order_agnostic",
            "order-agnostic",
            json!([
                {"key":"providers.order-agnostic.base_url","value":"https://gw.example/v1"},
                {"key":"providers.order-agnostic.transport","value":"anthropic_messages"}
            ]),
            "anthropic_messages",
            Some("https://gw.example/v1"),
        ),
        (
            "defaults_auth_to_none",
            "keyless-gw",
            json!([
                {"key":"providers.keyless-gw.transport","value":"openai_responses"},
                {"key":"providers.keyless-gw.base_url","value":"https://gw.example/v1"}
            ]),
            "openai_responses",
            Some("https://gw.example/v1"),
        ),
        (
            "unconfigured_builtin_needs_no_base_url",
            "zai",
            json!([{"key":"providers.zai.transport","value":"anthropic_messages"}]),
            "anthropic_messages",
            None,
        ),
    ] {
        let (status, accepted) = request(&host, "PATCH", json!({"updates": updates})).await;
        assert_eq!(status, StatusCode::OK, "case={case}: {accepted}");
        assert_eq!(accepted["changed"], true, "case={case}: {accepted}");
        for result in accepted["results"].as_array().unwrap() {
            assert_eq!(
                result["effect"], "accepted_reload_scheduled",
                "case={case}: {accepted}"
            );
        }
        let generation = accepted["reload"]["requested_generation"].as_u64().unwrap();
        assert!(generation > 0, "case={case}: {accepted}");
        await_reload_convergence(&host, generation).await;

        let persisted = crate::config::load_persisted_config_at(&config_path).unwrap();
        let stored = &persisted.providers[&ProviderId::parse(provider_id).unwrap()];
        assert_eq!(stored.transport.as_str(), expected_transport, "case={case}");
        if let Some(base_url) = expected_base_url {
            assert_eq!(stored.base_url, base_url, "case={case}");
        }
        if case == "defaults_auth_to_none" {
            assert_eq!(stored.auth.source, CredentialSource::None, "case={case}");
            assert_eq!(stored.auth.kind, CredentialKind::None, "case={case}");
        }
    }

    let (status, effective) = request(&host, "GET", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let self_hosted =
        provider_summary(&effective, "self-hosted-gw").expect("created provider visible");
    assert_eq!(
        self_hosted["configured_in_config"],
        json!(true),
        "{effective}"
    );
    assert_eq!(self_hosted["transport"], json!("openai_chat_completions"));
    assert_eq!(self_hosted["base_url"], json!("https://gw.example/v1"));
    assert_eq!(self_hosted["discovery"]["kind"], json!("openai_models"));

    let keyless = provider_summary(&effective, "keyless-gw").expect("keyless provider visible");
    assert_eq!(keyless["credential_source"], json!("none"), "{effective}");
    assert_eq!(keyless["credential_kind"], json!("none"), "{effective}");
    assert_eq!(keyless["credential_configured"], json!(true), "{effective}");
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn transport_declaration_rejects_invalid_updates() {
    let (_home, host) = host();
    let generation_before = host.config_reload_status().requested_generation;

    // `ProviderId::parse` normalizes case, so invalid characters (spaces)
    // are rejected by the config layer; unknown transports list valid values.
    for (case, updates, key, expected_substrings) in [
            (
                "missing_base_url",
                json!([{"key":"providers.orphan-gw.transport","value":"openai_chat_completions"}]),
                "providers.orphan-gw.transport",
                vec![
                    "provider orphan-gw was created by this update batch but requires providers.orphan-gw.base_url",
                ],
            ),
            (
                "unknown_provider_non_transport_key",
                json!([{"key":"providers.mystery-gw.auth.source","value":"none"}]),
                "providers.mystery-gw.auth.source",
                vec!["provider mystery-gw not found"],
            ),
            (
                "invalid_provider_id",
                json!([
                    {"key":"providers.bad id.transport","value":"openai_chat_completions"},
                    {"key":"providers.bad id.base_url","value":"https://gw.example/v1"}
                ]),
                "providers.bad id.transport",
                vec!["invalid provider id bad id"],
            ),
            (
                "invalid_transport_vocabulary",
                json!([
                    {"key":"providers.gw.transport","value":"bogus"},
                    {"key":"providers.gw.base_url","value":"https://gw.example/v1"}
                ]),
                "providers.gw.transport",
                vec![
                    "invalid provider transport bogus",
                    "openai_chat_completions",
                    "gemini_generate_content",
                ],
            ),
        ] {
            let (status, rejected) = request(&host, "PATCH", json!({"updates": updates})).await;
            assert_eq!(status, StatusCode::OK, "case={case}: {rejected}");
            assert_eq!(rejected["changed"], false, "case={case}: {rejected}");
            for result in rejected["results"].as_array().unwrap() {
                assert_eq!(result["effect"], "rejected", "case={case}: {rejected}");
            }
            let reason = rejected_reason(&rejected, key);
            for expected in expected_substrings {
                assert!(reason.contains(expected), "case={case}: {reason}");
            }
        }

    assert_eq!(
        host.config_reload_status().requested_generation,
        generation_before
    );
    let persisted =
        crate::config::load_persisted_config_at(&host.config().config_file_path).unwrap();
    assert!(!persisted
        .providers
        .contains_key(&ProviderId::parse("orphan-gw").unwrap()));
    host.shutdown().await.unwrap();
}
