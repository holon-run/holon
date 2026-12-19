pub use holon_client::wire::{
    ModelConfigMigrationRequest, RuntimeConfigReadResponse, RuntimeConfigReloadState,
    RuntimeConfigReloadStatus, RuntimeConfigUpdateEffect, RuntimeConfigUpdateEntry,
    RuntimeConfigUpdateRequest, RuntimeConfigUpdateResponse, RuntimeConfigUpdateResult,
    RuntimeHealthResponse,
};

use super::*;
use crate::{
    config::{
        normalize_credential_profile_fields, runtime_acp_write_key, set_provider_headers,
        set_runtime_acp_json_key, unset_provider_headers, ApiPromptConfigFile, AppConfig,
        CredentialProfileFile, ProviderConfigFile, ProviderEndpointId, ProviderId,
    },
    daemon::RuntimeStatusResponse,
    runtime::AcpInteractionOutcome,
    runtime_db::RuntimeDbProtectionStatus,
};
use anyhow::Context as _;
use holon_client::wire::{
    ControlAgentEnqueueRequest, ControlAgentExecutionDriverInput, ControlAgentInvokeRequest,
    ControlAgentInvokeTarget, ControlAgentSendMessageRequest, RuntimeCredentialMutationResponse,
    RuntimeProviderHeaderUpdate, SetRuntimeCredentialRequest, WorkspaceListEntry,
    WorkspaceListQuery, WorkspaceListResponse,
};
use holon_domain::{
    CallbackDeliveryMode, ExternalTriggerRecord, ExternalTriggerStatus,
    HOLON_CALLER_AGENT_ID_HEADER, TOOL_ENQUEUE_SUBSYSTEM,
};
use schemars::JsonSchema;

pub(crate) async fn prompt_body_limit(
    State(state): State<Arc<AppState>>,
    mut request: AxumRequest<Body>,
    next: Next,
) -> AxumResponse {
    use tower::{Layer, ServiceExt};

    let limits = state.host.config().stored_config.api.prompt.clone();
    let body_max_bytes = limits.body_max_bytes();
    request.extensions_mut().insert(limits);
    match DefaultBodyLimit::max(body_max_bytes)
        .layer(next)
        .oneshot(request)
        .await
    {
        Ok(response) => response,
        Err(error) => match error {},
    }
}
const MAX_TRACE_SEARCH_RESULTS: usize = 100;

#[cfg(test)]
mod setup_tests {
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
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        (status, body)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn config_lock_contention_keeps_async_executor_responsive() {
        let (_home, host) = host();
        let transaction =
            crate::config::PersistedConfigTransaction::begin(&host.config().config_file_path)
                .unwrap();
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
            4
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
                    crate::runtime_db::RuntimeDbReaderConfig::new(
                        ordinary_value,
                        preparation_value
                    )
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
            4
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
        let persisted: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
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
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDecisionTestRequest {
    #[serde(default)]
    pub question: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RuntimeDecisionTestResponse {
    pub ok: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

pub async fn runtime_decision_test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<RuntimeDecisionTestRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;

    let runtime = state.host.default_runtime().await.map_err(error_response)?;
    let question = request
        .question
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Return the connectivity candidate.".to_owned());
    let request = decision_core::DecisionRequest {
        request_id: format!(
            "holon-control-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ),
        input: json!({ "question": question }),
        candidates: vec![json!({ "id": "connectivity", "label": "Decision provider reachable" })],
        schema: "Select the connectivity candidate or abstain.".to_owned(),
        schema_version: "1".to_owned(),
        metadata: [("integration".to_owned(), "holon-control-test".to_owned())]
            .into_iter()
            .collect(),
        deadline_ms: Some(5_000),
    };

    let result = runtime.execute_advisory_decision(request).await;
    let response = match result {
        Ok((response, _provider, _model)) => {
            let outcome = match response.outcome {
                decision_core::DecisionOutcome::Rank { .. } => "rank",
                decision_core::DecisionOutcome::Select { .. } => "select",
                decision_core::DecisionOutcome::Abstain { .. } => "abstain",
                decision_core::DecisionOutcome::Fallback { .. } => "fallback",
            };
            RuntimeDecisionTestResponse {
                ok: true,
                status: "ready".to_owned(),
                outcome: Some(outcome.to_owned()),
                confidence: response.confidence,
                elapsed_ms: response.elapsed_ms,
                error_code: None,
            }
        }
        Err(_) => RuntimeDecisionTestResponse {
            ok: false,
            status: "failed".to_owned(),
            outcome: None,
            confidence: None,
            elapsed_ms: None,
            error_code: Some("decision_provider_test_failed".to_owned()),
        },
    };
    Ok(Json(response))
}

pub async fn runtime_decision_local_onnx_preset(
    Path(preset): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let config = state.host.config();
    let status =
        crate::runtime::decision_models::local_onnx_preset_status(&config.home_dir, &preset)
            .map_err(error_response)?;
    Ok(Json(status))
}

pub async fn runtime_decision_local_onnx_preset_download(
    Path(preset): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let home_dir = state.host.config().home_dir.clone();
    let status = tokio::task::spawn_blocking(move || {
        crate::runtime::decision_models::download_local_onnx_preset(&home_dir, &preset)
    })
    .await
    .map_err(|error| error_response(anyhow::anyhow!("model download task failed: {error}")))?
    .map_err(error_response)?;
    Ok(Json(status))
}

pub async fn runtime_decision_local_onnx_preset_cancel(
    Path(preset): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let home_dir = state.host.config().home_dir.clone();
    let status = tokio::task::spawn_blocking(move || {
        crate::runtime::decision_models::cancel_local_onnx_preset(&home_dir, &preset)
    })
    .await
    .map_err(|error| {
        error_response(anyhow::anyhow!(
            "model download cancel task failed: {error}"
        ))
    })?
    .map_err(error_response)?;
    Ok(Json(status))
}

pub async fn runtime_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime_service = state
        .runtime_service
        .as_ref()
        .ok_or_else(|| service_unavailable("runtime service metadata is unavailable"))?;
    let agents = state
        .host
        .public_agent_activity_snapshots()
        .await
        .map_err(error_response)?;
    let mut activity = crate::daemon::activity_from_snapshots(&agents);
    // Live per-boot counters next to the snapshot-derived activity (#4711).
    let (quarantined_agents, quarantined_omitted) = state.host.quarantined_agent_activity().await;
    activity.quarantined_agent_count = quarantined_agents.len();
    activity.quarantined_agents = quarantined_agents;
    activity.quarantined_agents_omitted = quarantined_omitted;
    activity.needs_attention_deletion_count = state
        .host
        .runtime_db()
        .agent_deletions()
        .count_needs_attention()
        .map_err(error_response)?;
    let last_failure = agents
        .into_iter()
        .filter_map(|agent| agent.last_runtime_failure)
        .max_by(|left, right| left.occurred_at.cmp(&right.occurred_at));
    let (startup_surface, runtime_surface) = runtime_surfaces(&state);
    let protection = state.host.runtime_db().protection_status();
    let mut response = apply_runtime_db_protection(
        runtime_service.status_response(activity, last_failure, startup_surface, runtime_surface),
        protection,
    );
    if let Ok(exclusive) = state.host.mcp_exclusive_source_diagnostics().await {
        if !exclusive.is_empty() {
            response.exclusive_event_sources = Some(exclusive);
        }
    }
    Ok(Json(response))
}

/// Unauthenticated liveness/readiness probe for the listen-first startup
/// window (#4713). Answers 200 while the runtime serves, reporting the
/// structured startup phase instead of refusing connections during startup
/// recovery. Requires no control token: it exposes only liveness, phase
/// names, elapsed time, recovery counters, and path-free disk monitor diagnostics.
pub async fn health(
    State(state): State<Arc<AppState>>,
) -> Result<Json<RuntimeHealthResponse>, (StatusCode, Json<Value>)> {
    let runtime_service = state
        .runtime_service
        .as_ref()
        .ok_or_else(|| service_unavailable("runtime service metadata is unavailable"))?;
    let startup = runtime_service.startup_progress();
    Ok(Json(RuntimeHealthResponse {
        ok: true,
        healthy: runtime_service.healthy(),
        startup,
        disk_monitor: runtime_service.disk_monitor_status(),
    }))
}

/// Fallback for every route the startup probe router does not serve (#4713).
///
/// Business routes only exist on the full router installed after startup
/// recovery completes. Answering 503 with a retry hint, instead of the
/// router's default 404, lets clients distinguish "daemon is starting" from
/// "no such route"/"no daemon" and keeps existing 503-retry conventions
/// working through the startup window. The richer structured signal stays on
/// `/health` and `runtime status`.
pub async fn startup_route_unavailable() -> AxumResponse {
    let (status, body) = service_unavailable(
        "daemon startup is in progress; business routes become available once startup completes",
    );
    (status, [(axum::http::header::RETRY_AFTER, "1")], body).into_response()
}

pub async fn startup_queue_route_unavailable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> AxumResponse {
    let path = uri.path().strip_prefix("/api").unwrap_or(uri.path());
    let reason = if (path == "/status" || path.starts_with("/control/agents/default/"))
        && authorize_control(&headers, &state).is_ok()
    {
        format!(
            "default agent `{}` is unavailable: startup queue failure",
            state.host.config().default_agent_id
        )
    } else {
        "operation unavailable: startup queue failure".into()
    };
    service_unavailable(&reason).into_response()
}

/// `runtime status` for the pre-recovery listener (#4713).
///
/// Structurally identical to [`runtime_status`] but omits host activity
/// snapshots, which must not be read before startup recovery finishes. It
/// exists only so `daemon status` observes a compatible, structured Starting
/// runtime instead of a 404 during the recovery window.
pub async fn startup_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime_service = state
        .runtime_service
        .as_ref()
        .ok_or_else(|| service_unavailable("runtime service metadata is unavailable"))?;
    let (startup_surface, runtime_surface) = runtime_surfaces(&state);
    let activity = crate::daemon::RuntimeActivitySummary {
        state: crate::daemon::RuntimeActivityState::Idle,
        active_agent_count: 0,
        active_task_count: 0,
        processing_agent_count: 0,
        waiting_agent_count: 0,
        // Pre-recovery placeholder counts; the response drops the activity
        // object below anyway and startup recovery must not read these
        // surfaces yet (#4713).
        quarantined_agent_count: 0,
        quarantined_agents: Vec::new(),
        quarantined_agents_omitted: 0,
        needs_attention_deletion_count: 0,
    };
    let mut response =
        runtime_service.status_response(activity, None, startup_surface, runtime_surface);
    response.activity = None;
    Ok(Json(response))
}

pub async fn runtime_readiness(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime_service = state
        .runtime_service
        .as_ref()
        .ok_or_else(|| service_unavailable("runtime service metadata is unavailable"))?;
    let (startup_surface, runtime_surface) = runtime_surfaces(&state);
    let protection = state.host.runtime_db().protection_status();
    let response = apply_runtime_db_protection(
        runtime_service.readiness_response(startup_surface, runtime_surface),
        protection,
    );
    Ok(Json(response))
}

fn apply_runtime_db_protection(
    mut response: RuntimeStatusResponse,
    protection: RuntimeDbProtectionStatus,
) -> RuntimeStatusResponse {
    response.healthy &= protection.is_healthy();
    response.runtime_db_protection = Some(protection);
    response
}

pub async fn runtime_performance(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    Ok(Json(diagnostics::performance_snapshot()))
}

pub async fn runtime_metrics(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    Ok((
        [(CONTENT_TYPE, crate::openmetrics::CONTENT_TYPE)],
        crate::openmetrics::render(&diagnostics::performance_snapshot()),
    ))
}

pub async fn runtime_traces(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    Ok(Json(crate::observability::recent_trace_summaries()))
}

pub async fn runtime_trace(
    Path(trace_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let trace = if let Some(trace) = crate::observability::recent_trace(&trace_id) {
        Some(trace)
    } else {
        crate::diagnostics_store::persistent_trace(
            &state.host.config().diagnostics_db_path(),
            &trace_id,
        )
        .map_err(error_response)?
    };
    trace
        .map(Json)
        .ok_or_else(|| not_found(format!("trace {trace_id} not found")))
}

#[derive(Debug, Deserialize)]
pub struct RuntimeTraceSearchQuery {
    pub query: String,
}

pub async fn runtime_trace_search(
    Query(query): Query<RuntimeTraceSearchQuery>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    if query.query.trim().is_empty() {
        return Err(bad_request("trace search query must not be empty"));
    }
    let query = query.query.trim();
    let traces = crate::observability::search_recent_traces(query);
    let persisted = crate::diagnostics_store::search_persistent_traces(
        &state.host.config().diagnostics_db_path(),
        query,
        MAX_TRACE_SEARCH_RESULTS,
    )
    .map_err(error_response)?;
    Ok(Json(merge_trace_search_results(traces, persisted)))
}

fn merge_trace_search_results(
    mut traces: Vec<crate::observability::RecentTraceSummary>,
    persisted: Vec<crate::observability::RecentTraceSummary>,
) -> Vec<crate::observability::RecentTraceSummary> {
    for trace in persisted {
        if !traces
            .iter()
            .any(|candidate| candidate.trace_id == trace.trace_id)
        {
            traces.push(trace);
        }
    }
    traces.sort_by(|left, right| right.completed_at.cmp(&left.completed_at));
    traces.truncate(MAX_TRACE_SEARCH_RESULTS);
    traces
}

pub async fn scheduler_repair_inspect(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let inspection = state
        .host
        .public_agent_scheduler_repair_inspection(&agent_id)
        .map_err(agent_access_error)?;
    Ok(Json(inspection))
}

pub async fn scheduler_repair_apply(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::runtime::SchedulerRepairRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    Ok(Json(
        runtime
            .apply_scheduler_repair(request)
            .await
            .map_err(error_response)?,
    ))
}

fn runtime_config_reload_status(host: &crate::host::RuntimeHost) -> RuntimeConfigReloadStatus {
    let status = host.config_reload_status();
    let state = match status.state {
        crate::host::ConfigReloadState::Idle => RuntimeConfigReloadState::Idle,
        crate::host::ConfigReloadState::Applying => RuntimeConfigReloadState::Applying,
        crate::host::ConfigReloadState::Completed => RuntimeConfigReloadState::Completed,
        crate::host::ConfigReloadState::Failed => RuntimeConfigReloadState::Failed,
    };
    RuntimeConfigReloadStatus {
        requested_generation: status.requested_generation,
        completed_generation: status.completed_generation,
        state,
        last_error: status.last_error,
    }
}

pub async fn runtime_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let before_reload = runtime_config_reload_status(&state.host);
    let config = state.host.config();
    let reload = runtime_config_reload_status(&state.host);
    let mut setup = runtime_config_setup(&config, &reload);
    if before_reload != reload {
        setup.status = crate::onboarding::RuntimeSetupStatus::Blocked;
        setup.actions.clear();
    }
    Ok(Json(RuntimeConfigReadResponse {
        ok: true,
        config_file_path: config.config_file_path.clone(),
        runtime_surface: RuntimeConfigSurface::new(&config),
        reload,
        setup,
    }))
}

fn runtime_config_setup(
    config: &AppConfig,
    reload: &RuntimeConfigReloadStatus,
) -> crate::onboarding::RuntimeSetup {
    if matches!(
        reload.state,
        RuntimeConfigReloadState::Applying | RuntimeConfigReloadState::Failed
    ) || reload.requested_generation > reload.completed_generation
    {
        return crate::onboarding::RuntimeSetup {
            status: crate::onboarding::RuntimeSetupStatus::Blocked,
            default_model: Some(config.default_model.as_string()),
            provider: Some(config.default_model.provider.as_str().into()),
            actions: Vec::new(),
        };
    }
    crate::onboarding::runtime_setup(config)
}

pub async fn runtime_config_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RuntimeConfigUpdateRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    tokio::task::spawn_blocking(move || runtime_config_update_blocking(state, request))
        .await
        .map_err(|error| error_response(anyhow!("config update task failed: {error}")))?
}

fn runtime_config_update_blocking(
    state: Arc<AppState>,
    request: RuntimeConfigUpdateRequest,
) -> Result<Json<RuntimeConfigUpdateResponse>, (StatusCode, Json<Value>)> {
    let config = state.host.config();
    let transaction =
        PersistedConfigTransaction::begin(&config.config_file_path).map_err(error_response)?;
    let stored = transaction.load().map_err(error_response)?;
    let mut candidate = stored.clone();
    let mut reader_limits = candidate.runtime.db_readers.clone();
    let mut results = Vec::new();
    let created_provider_ids = stage_custom_provider_creations(&mut candidate, &request.updates);

    for update in request.updates {
        if !is_runtime_mutable_config_key(&update.key) {
            let reason = match runtime_acp_write_key(&update.key) {
                Some(Err(error)) => error.to_string(),
                _ => "unsupported or startup-only config key".into(),
            };
            results.push(RuntimeConfigUpdateResult {
                key: update.key,
                effect: RuntimeConfigUpdateEffect::Rejected,
                reason,
            });
            continue;
        }

        // Check the persisted candidate under the writer lock, not the live view.
        if update.unset {
            if let Some(id) = runtime_provider_root(&update.key)
                .and_then(|id| ProviderId::parse(id).ok())
                .filter(|id| !candidate.providers.contains_key(id))
            {
                results.push(RuntimeConfigUpdateResult {
                    key: update.key,
                    effect: RuntimeConfigUpdateEffect::AcceptedNoChange,
                    reason: format!("provider {} is not configured", id.as_str()),
                });
                continue;
            }
        }

        let result = if update.unset {
            if crate::config::is_runtime_db_reader_config_key(&update.key) {
                crate::config::stage_runtime_db_reader_update(&mut reader_limits, &update.key, None)
            } else {
                unset_config_key(&mut candidate, &update.key)
            }
        } else {
            match update.value {
                Some(value) if runtime_acp_write_key(&update.key).is_some() => {
                    set_runtime_acp_json_key(&mut candidate, &update.key, value)
                }
                Some(value) if runtime_provider_root(&update.key).is_some() => {
                    replace_runtime_provider(&mut candidate, &update.key, value)
                }
                Some(value) if runtime_provider_header_layer(&update.key).is_some() => {
                    update_runtime_provider_headers(&mut candidate, &update.key, value)
                }
                Some(value) => {
                    let raw = config_value_as_raw(value);
                    if crate::config::is_runtime_db_reader_config_key(&update.key) {
                        crate::config::stage_runtime_db_reader_update(
                            &mut reader_limits,
                            &update.key,
                            Some(&raw),
                        )
                    } else {
                        set_config_key(&mut candidate, &update.key, &raw)
                    }
                }
                None => Err(anyhow!(
                    "runtime config update for {} requires value or unset=true",
                    update.key
                )),
            }
        };

        match result {
            Ok(()) => {
                results.push(RuntimeConfigUpdateResult {
                    key: update.key,
                    effect: RuntimeConfigUpdateEffect::AcceptedRequiresRestart,
                    reason: "persisted in config.json; the running host keeps its current effective config until restart/reload support is added".into(),
                });
            }
            Err(error) => results.push(RuntimeConfigUpdateResult {
                key: update.key,
                effect: RuntimeConfigUpdateEffect::Rejected,
                reason: error.to_string(),
            }),
        }
    }

    reject_creations_missing_base_url(&mut candidate, &created_provider_ids, &mut results);

    candidate.runtime.db_readers = reader_limits;
    if results
        .iter()
        .any(|result| result.effect == RuntimeConfigUpdateEffect::Rejected)
    {
        reject_accepted_runtime_config_results(
            &mut results,
            "batch rejected; no runtime config updates were persisted",
        );
    } else if let Err(error) = validate_runtime_config_candidate(&config, &candidate) {
        reject_accepted_runtime_config_results(
            &mut results,
            &format!("updated config is invalid: {error}"),
        );
    }

    let changed = results
        .iter()
        .any(|result| result.effect == RuntimeConfigUpdateEffect::AcceptedRequiresRestart);

    if changed {
        let _writer = state
            .host
            .context_resources()
            .begin_write()
            .map_err(error_response)?;
        transaction.save(&candidate).map_err(error_response)?;
        let generation = if results.iter().any(|result| {
            result.effect == RuntimeConfigUpdateEffect::AcceptedRequiresRestart
                && result.key != "runtime.inbox_max_payload_bytes"
        }) {
            Some(
                state
                    .host
                    .schedule_config_reload()
                    .map_err(error_response)?,
            )
        } else {
            None
        };
        for result in &mut results {
            if result.effect == RuntimeConfigUpdateEffect::AcceptedRequiresRestart {
                if crate::config::is_runtime_db_reader_config_key(&result.key) {
                    result.reason = "persisted in config.json; reader pool limits take effect after daemon restart".into();
                } else if result.key == "runtime.inbox_max_payload_bytes" {
                    result.reason = "persisted in config.json; the inbox payload limit takes effect after daemon restart".into();
                } else if let Some(generation) = generation {
                    result.effect = RuntimeConfigUpdateEffect::AcceptedReloadScheduled;
                    result.reason = format!(
                        "persisted in config.json; reload generation {generation} scheduled"
                    );
                }
            }
        }
    }
    let before_reload = runtime_config_reload_status(&state.host);
    let config = state.host.config();
    let reload = runtime_config_reload_status(&state.host);
    let mut setup = runtime_config_setup(&config, &reload);
    if before_reload != reload {
        setup.status = crate::onboarding::RuntimeSetupStatus::Blocked;
        setup.actions.clear();
    }
    Ok(Json(RuntimeConfigUpdateResponse {
        ok: true,
        changed,
        config_file_path: config.config_file_path.clone(),
        results,
        runtime_surface: RuntimeConfigSurface::new(&config),
        reload,
        setup,
    }))
}

fn runtime_provider_root(key: &str) -> Option<&str> {
    key.strip_prefix("providers.")
        .filter(|id| !id.contains('.'))
}

fn replace_runtime_provider(
    candidate: &mut HolonConfigFile,
    key: &str,
    value: Value,
) -> Result<()> {
    let id = ProviderId::parse(runtime_provider_root(key).expect("a provider root key"))?;
    let provider = serde_json::from_value::<ProviderConfigFile>(value)
        .map_err(|_| anyhow!("invalid provider definition for {key}"))?;
    // Validate the full definition before replacing it; the final candidate
    // validation also checks cross-provider and model references.
    crate::config::validate_provider_config(&id, &provider)?;
    candidate.providers.insert(id, provider);
    Ok(())
}

fn runtime_provider_header_layer(key: &str) -> Option<(&str, Option<&str>)> {
    let layer = key.strip_prefix("providers.")?.strip_suffix(".headers")?;
    match layer.split_once('.') {
        Some((provider, rest)) => Some((provider, Some(rest.strip_prefix("endpoints.")?))),
        None => Some((layer, None)),
    }
}

fn update_runtime_provider_headers(
    candidate: &mut HolonConfigFile,
    key: &str,
    value: Value,
) -> Result<()> {
    let (provider, endpoint) =
        runtime_provider_header_layer(key).expect("a provider header layer key");
    let provider = ProviderId::parse(provider)?;
    let endpoint = endpoint.map(ProviderEndpointId::parse).transpose()?;
    let update = serde_json::from_value::<RuntimeProviderHeaderUpdate>(value)
        .map_err(|_| anyhow!("invalid provider header update for {key}"))?;
    match update {
        RuntimeProviderHeaderUpdate::Set(entries) => {
            set_provider_headers(candidate, &provider, endpoint.as_ref(), &entries)?;
        }
        RuntimeProviderHeaderUpdate::Unset(names) => {
            unset_provider_headers(candidate, &provider, endpoint.as_ref(), &names)?;
        }
    }
    Ok(())
}

pub async fn runtime_config_migrate_model_routes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ModelConfigMigrationRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let report = state
        .host
        .migrate_model_config_routes(request.write)
        .await
        .map_err(error_response)?;
    if request.write && report.ok && report.config.changed {
        state
            .host
            .schedule_config_reload()
            .map_err(error_response)?;
    }
    Ok(Json(report))
}

fn reject_accepted_runtime_config_results(results: &mut [RuntimeConfigUpdateResult], reason: &str) {
    for result in results {
        if result.effect == RuntimeConfigUpdateEffect::AcceptedRequiresRestart {
            result.effect = RuntimeConfigUpdateEffect::Rejected;
            if result.reason.is_empty() {
                result.reason = reason.into();
            } else {
                result.reason = format!("{reason}: {}", result.reason);
            }
        }
    }
}

fn validate_runtime_config_candidate(
    config: &crate::config::AppConfig,
    candidate: &HolonConfigFile,
) -> Result<()> {
    // Auth joins the candidate validation so both write surfaces (daemon
    // update API and offline CLI) reject an invalid auth section before it
    // is persisted (issue #4725).
    crate::config::authentication::validate_auth_candidate(&candidate.auth)?;
    candidate.runtime.db_readers.resolve()?;
    let credentials = load_credential_store_at(&credential_store_path(&config.home_dir))?;
    crate::web::materialize_web_config(&candidate.web, &credentials)?;
    let mut candidate_config = config.clone();
    candidate_config.stored_config = candidate.clone();
    candidate_config.validated_model_overrides = crate::config::resolve_model_catalog(candidate)?;
    // Rebuild the provider registry from the candidate so route validation
    // sees newly added endpoints/plans, then verify model.route_options and
    // models.routes reference resolvable endpoints.
    // `~/.claude/settings.json` is only an optional Claude-compatible env
    // source; a damaged file must not reject unrelated runtime config updates
    // per field. Report its single aggregated diagnostic instead.
    let claude_settings = crate::config::load_settings_env();
    if let Some(diagnostic) = claude_settings.diagnostic() {
        tracing::warn!(target: "holon::config", "{diagnostic}");
    }
    candidate_config.providers = crate::config::resolve_provider_registry(
        candidate,
        &claude_settings.into_env(),
        &credentials,
    )?;
    candidate_config.validate_model_route_options()?;
    // Reject incomplete decision routes here: an invalid persisted route aborts
    // every later config reload and blocks runtime spawn on restart.
    crate::runtime::decision_openai::validate_shared_decision_config(
        &candidate.decision,
        &candidate_config,
    )?;
    Ok(())
}

fn is_runtime_mutable_config_key(key: &str) -> bool {
    matches!(
        key,
        "auth.mode"
            | "auth"
            | "auth.oidc.issuer_url"
            | "auth.oidc.client_id"
            | "auth.oidc.client_secret_env"
            | "auth.oidc.redirect_uri"
            | "auth.session.absolute_ttl_seconds"
            | "auth.session.idle_ttl_seconds"
            | "api.cors.enabled"
            | "api.cors.allowed_origins"
            | "api.cors.allowed_methods"
            | "api.cors.allowed_headers"
            | "api.cors.allow_credentials"
            | "api.cors.max_age_seconds"
            | "api.csrf.trusted_origins"
            | "api.prompt.attachment_max_bytes"
            | "local_apps.max_asset_bytes"
            | "local_apps.csp"
            | "model.default"
            | "model.route_options"
            | "model.fallbacks"
            | "vision.default"
            | "image_generation.default"
            | "models.catalog"
            | "model.unknown_fallback"
            | "model.unknown_fallback.context_window_tokens"
            | "model.unknown_fallback.effective_context_window_percent"
            | "model.unknown_fallback.prompt_budget_estimated_tokens"
            | "model.unknown_fallback.compaction_trigger_estimated_tokens"
            | "model.unknown_fallback.compaction_keep_recent_estimated_tokens"
            | "model.unknown_fallback.runtime_max_output_tokens"
            | "runtime.max_output_tokens"
            | "runtime.default_tool_output_tokens"
            | "runtime.max_tool_output_tokens"
            | "runtime.disable_provider_fallback"
            | "runtime.db_readers.ordinary_max_connections"
            | "runtime.db_readers.preparation_max_connections"
            | "runtime.inbox_max_payload_bytes"
            | "runtime.daemon_disk_monitor_enabled"
            | "runtime.daemon_disk_monitor_interval_secs"
            | "runtime.daemon_disk_warn_free_bytes"
            | "runtime.daemon_disk_warn_free_percent"
            | "runtime.command_task_min_free_disk_bytes"
            | "runtime.command_task_min_free_disk_percent"
            | "decision.enabled"
            | "decision.model"
            | "decision.local_onnx.enabled"
            | "decision.local_onnx.preset"
            | "decision.local_onnx.model_dir"
            | "decision.local_onnx.variant"
            | "decision.local_onnx.num_threads"
            | "decision.local_onnx.checksum"
            | "decision.timeout_ms"
            | "decision.max_tokens"
            | "decision.concurrency"
            | "decision.queue_capacity"
            | "decision.tools.enabled"
            | "decision.tools.max_calls_per_turn"
            | "decision.tools.timeout_ms"
            | "decision.tools.min_confidence"
    ) || matches!(runtime_acp_write_key(key), Some(Ok(())))
        || key.starts_with("runtime.retention.")
        || key.starts_with("providers.")
        || key.starts_with("agent_templates.")
        || key.starts_with("web.")
}

fn config_value_as_raw(value: Value) -> String {
    match value {
        Value::String(value) => value,
        other => other.to_string(),
    }
}

/// D1: a `providers.<id>.transport` write declares a custom provider when the id
/// is neither configured nor built-in. The stub is created before the batch is
/// applied so the order of updates inside one request never decides whether the
/// rest of the keys land.
///
/// Ids and transports that fail to parse stay on the per-key path: they report
/// the same rejection they would without creation support.
fn stage_custom_provider_creations(
    candidate: &mut crate::config::HolonConfigFile,
    updates: &[RuntimeConfigUpdateEntry],
) -> Vec<crate::config::ProviderId> {
    let mut created = Vec::new();
    for update in updates {
        if update.unset || !is_runtime_mutable_config_key(&update.key) {
            continue;
        }
        let Some(id) = update
            .key
            .strip_prefix("providers.")
            .and_then(|rest| rest.strip_suffix(".transport"))
        else {
            continue;
        };
        if id.is_empty() || id.contains('.') {
            continue;
        }
        let Some(value) = update.value.clone() else {
            continue;
        };
        let (Ok(id), Ok(transport)) = (
            crate::config::ProviderId::parse(id),
            crate::config::ProviderTransportKind::parse(&config_value_as_raw(value)),
        ) else {
            continue;
        };
        if let Ok(true) = crate::config::create_custom_provider_stub(candidate, &id, transport) {
            created.push(id);
        }
    }
    created
}

/// A created custom provider is only complete with a `base_url` in the same
/// batch. Without one the transport entry reports the missing key, which the
/// existing batch rejection turns into an all-rejected response.
fn reject_creations_missing_base_url(
    candidate: &crate::config::HolonConfigFile,
    created_provider_ids: &[crate::config::ProviderId],
    results: &mut [RuntimeConfigUpdateResult],
) {
    for id in created_provider_ids {
        let has_base_url = candidate
            .providers
            .get(id)
            .is_some_and(|provider| !provider.base_url.trim().is_empty());
        if has_base_url {
            continue;
        }
        let transport_key = format!("providers.{}.transport", id.as_str());
        if let Some(result) = results
            .iter_mut()
            .find(|result| result.key == transport_key)
        {
            result.effect = RuntimeConfigUpdateEffect::Rejected;
            result.reason = format!(
                "provider {} was created by this update batch but requires providers.{}.base_url",
                id.as_str(),
                id.as_str()
            );
        }
    }
}

#[derive(Debug, Serialize)]
struct CredentialListResponse {
    ok: bool,
    profiles: Vec<CredentialProfileStatus>,
}

pub async fn list_credentials(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let config = state.host.config();
    let path = credential_store_path(&config.home_dir);
    let caller = declared_control_caller(&headers)?;
    tracing::debug!(?caller, "list runtime credential profiles");
    let profiles = list_credential_profiles_at(&path).map_err(error_response)?;
    Ok(Json(CredentialListResponse { ok: true, profiles }))
}

pub async fn set_credential(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(profile): Path<String>,
    ApiJson(request): ApiJson<SetRuntimeCredentialRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let kind = CredentialKind::parse(&request.kind).map_err(error_response)?;
    let caller = declared_control_caller(&headers)?;
    tracing::debug!(?caller, "set runtime credential");
    let entry = normalize_credential_profile_fields(CredentialProfileFile {
        kind,
        material: request.material,
        username: request.username,
        password: request.password,
        fields: request.fields,
        headers: request.headers,
        http_binding: None,
        oauth: None,
    })
    .map_err(error_response)?;
    let (profile_status, reload_generation) = state
        .host
        .update_runtime_credential(&profile, Some(entry))
        .await
        .map_err(error_response)?;
    Ok(Json(RuntimeCredentialMutationResponse {
        ok: true,
        profile: profile_status,
        reload_generation,
    }))
}

pub async fn delete_credential(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(profile): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let caller = declared_control_caller(&headers)?;
    tracing::debug!(?caller, "remove runtime credential");
    let (profile_status, reload_generation) = state
        .host
        .update_runtime_credential(&profile, None)
        .await
        .map_err(error_response)?;
    Ok(Json(RuntimeCredentialMutationResponse {
        ok: true,
        profile: profile_status,
        reload_generation,
    }))
}

pub(super) fn runtime_surfaces(
    state: &AppState,
) -> (crate::daemon::RuntimeStartupSurface, RuntimeConfigSurface) {
    let config = state.host.config();
    let startup_surface = crate::daemon::RuntimeStartupSurface {
        user_home_dir: config.user_home_dir.clone(),
        home_dir: config.home_dir.clone(),
        socket_path: config.socket_path.clone(),
        workspace_dir: config.workspace_dir.clone(),
        default_agent_id: config.default_agent_id.clone(),
        callback_base_url: config.callback_base_url.clone(),
        control_token_configured: config.control_token.is_some(),
        control_auth_mode: config.control_auth_mode.into(),
    };
    (startup_surface, RuntimeConfigSurface::new(&config))
}

pub async fn runtime_shutdown(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime_service = state
        .runtime_service
        .as_ref()
        .ok_or_else(|| service_unavailable("runtime service metadata is unavailable"))?;
    state.close_projection_reads().await;
    graceful_runtime_shutdown(&state.host, runtime_service)
        .await
        .map_err(error_response)?;
    Ok(Json(runtime_service.shutdown_response()))
}

pub async fn create_agent(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<ApiJson<CreateAgentRequest>, (StatusCode, Json<Value>)>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    // Unknown driver kinds are rejected by serde before host validation.
    // Give both kinds of invalid create requests the same 400 status.
    let ApiJson(request) = body.map_err(|(status, error)| match status {
        StatusCode::UNPROCESSABLE_ENTITY => (StatusCode::BAD_REQUEST, error),
        _ => (status, error),
    })?;
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class;
    let mut created = state
        .host
        .create_public_named_agent_for_user(
            &agent_id,
            request.template.as_deref(),
            request.name.as_deref(),
            // User-initiated creation without an initial_message field:
            // request the default bootstrap initialization turn (#2795).
            crate::host::AgentBootstrapExecution::Background,
            // One-time hint for the language of that first default reply.
            request.initial_response_language.as_deref(),
            request.execution_driver,
            request.acp_model,
        )
        .await
        .map_err(error_response)?;
    // Attach a job projection to the background bootstrap so clients can poll
    // progress; the durable bootstrap record stays the source of truth.
    let mut status = StatusCode::OK;
    if created.receipt.stage == crate::types::AgentCreateStage::Provisioning {
        status = StatusCode::ACCEPTED;
        if let Ok(crate::host::AgentBootstrapKick::Started(receiver)) =
            state.host.kick_agent_bootstrap(&agent_id)
        {
            created.receipt.job_id = Some(super::jobs::spawn_agent_bootstrap_job(
                &state, &agent_id, receiver,
            ));
        }
    }
    let audit = crate::types::AuditEvent::legacy(
        "agent_created",
        json!({
            "target_agent_id": agent_id,
            "admission_context": admission_context,
            "provided_trust": provided_trust,
            "receipt_id": created.receipt.receipt_id,
            "bootstrap": created.receipt.bootstrap,
        }),
    );
    if let Err(error) = state
        .host
        .append_agent_creation_audit(&agent_id, created.identity.incarnation, audit)
        .await
    {
        tracing::warn!(
            agent_id,
            error = %error,
            "agent core commit succeeded but agent_created audit append failed"
        );
    }
    Ok((status, Json(created)))
}

pub async fn agent_detail(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let detail = state
        .host
        .operator_agent_detail(&agent_id)
        .map_err(agent_access_error)?;
    Ok(Json(detail))
}

pub async fn agent_tree(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let bytes = state
        .host
        .operator_agent_tree()
        .await
        .map_err(error_response)?
        .into_json_bytes()
        .map_err(error_response)?;
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        bytes,
    ))
}

pub async fn repair_agent(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let (detail, receiver) = state
        .host
        .repair_public_agent_background(&agent_id)
        .await
        .map_err(agent_access_error)?;
    match receiver {
        Some(receiver) => {
            // A background reconcile was kicked: return the current snapshot
            // plus a job id clients can poll for completion.
            let job_id = super::jobs::spawn_agent_bootstrap_job(&state, &agent_id, receiver);
            Ok((
                StatusCode::ACCEPTED,
                Json(json!({
                    "ok": true,
                    "detail": detail,
                    "job_id": job_id,
                })),
            )
                .into_response())
        }
        None => Ok(Json(json!({ "ok": true, "detail": detail })).into_response()),
    }
}

pub async fn rename_agent(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RenameAgentRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    // Control authentication decides admission; the declared caller is an
    // audit trace only (#5051 / #4770), recorded with the rename event.
    let declared_caller = declared_control_caller(&headers)?;
    let detail = state
        .host
        .rename_agent(
            &agent_id,
            &request.name,
            "authenticated_operator_control",
            declared_caller,
        )
        .await
        .map_err(agent_access_error)?;
    Ok(Json(detail))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupPreflightQuery {
    expected_incarnation: u64,
}

pub async fn preflight_agent_cleanup(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    query: Result<Query<CleanupPreflightQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let _declared_caller = declared_control_caller(&headers)?;
    let Query(query) = query.map_err(|_| {
        http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new(
                "invalid_argument",
                "expected_incarnation query parameter is required and must be a non-negative integer; unknown query fields are not allowed",
            ),
        )
    })?;
    let preflight = state
        .host
        .preflight_control_plane_agent_cleanup(&agent_id, query.expected_incarnation)
        .await
        .map_err(agent_access_error)?;
    Ok(Json(AgentCleanupPreflightResponse {
        ok: true,
        preflight,
    }))
}

pub async fn promote_agent(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PromoteAgentRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    // Peer control-plane contract: declared caller is audit/trace only and
    // never grants or restricts promotion authority (#5572).
    let declared_caller = declared_control_caller(&headers)?;
    let result = state
        .host
        .promote_agent(
            &agent_id,
            request.name.as_deref(),
            request.expected_incarnation,
            request.expected_supervision_id.as_deref(),
            "authenticated_operator_control",
            declared_caller,
        )
        .await
        .map_err(agent_access_error)?;
    Ok(Json(PromoteAgentResponse {
        ok: true,
        promoted: result.promoted,
        already_promoted: result.already_promoted,
        supervision_id: result.supervision_id,
        supervisor_agent_id: result.supervisor_agent_id,
        supervisor_incarnation: result.supervisor_incarnation,
        closed_at: result.closed_at,
        detail: result.detail,
    }))
}

pub async fn delete_agent(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<DeleteAgentRequest>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    let admission =
        super::control_admission(&headers, &state).map_err(authentication_error_response)?;
    let declared_caller = declared_control_caller(&headers)?;

    if request.force {
        if request.archive && request.no_archive {
            return Err(bad_request(
                "cannot specify both archive=true and no_archive=true",
            ));
        }
        let archive_enabled = !request.no_archive;
        if request.dry_run {
            let preview = state
                .host
                .preview_force_delete_agent(
                    &agent_id,
                    request.expected_incarnation,
                    request.cascade_supervised_children,
                    archive_enabled,
                )
                .await
                .map_err(agent_access_error)?;
            return Ok(Json(ForceDeletePreviewResponse { ok: true, preview }).into_response());
        }
        if !request.confirm {
            return Err(http_error(
                StatusCode::BAD_REQUEST,
                HttpErrorEnvelope::new(
                    "force_delete_confirmation_required",
                    "force delete requires confirm=true; run dry_run=true first to preview target, incarnation, and impact",
                ),
            ));
        }
        let Some(expected_incarnation) = request.expected_incarnation else {
            return Err(http_error(
                StatusCode::BAD_REQUEST,
                HttpErrorEnvelope::new(
                    "force_delete_incarnation_required",
                    "force delete requires expected_incarnation; run dry_run=true to read the current incarnation",
                ),
            ));
        };
        let reason = request.reason.as_deref().unwrap_or("").trim().to_owned();
        if reason.is_empty() {
            return Err(http_error(
                StatusCode::BAD_REQUEST,
                HttpErrorEnvelope::new(
                    "force_delete_reason_required",
                    "force delete requires a non-empty reason",
                ),
            ));
        }
        let (identity, job, created) = state
            .host
            .begin_force_delete_agent(
                &agent_id,
                holon_runtime::host::ForceDeleteSubmitOptions {
                    expected_incarnation,
                    reason,
                    confirm: true,
                    cascade_supervised_children: request.cascade_supervised_children,
                    archive: archive_enabled,
                    confirmation_token: request.confirmation_token,
                    control_principal: operator_principal(admission),
                    declared_caller_agent_id: declared_caller.map(str::to_owned),
                },
            )
            .await
            .map_err(agent_access_error)?;
        return Ok(Json(AgentDeletionResponse {
            resources: state
                .host
                .runtime_db()
                .deletion_resource_counts(&job.deletion_id)
                .map_err(error_response)?,
            ok: true,
            created,
            identity: crate::types::AgentIdentityView::from_record(
                &identity,
                &state.host.config().default_agent_id,
            ),
            job,
            caller_supervision_warning: None,
        })
        .into_response());
    }

    if request.dry_run
        || request.confirm
        || request.reason.is_some()
        || request.confirmation_token.is_some()
        || request.no_archive
    {
        return Err(bad_request(
            "dry_run, confirm, reason, confirmation_token, and no_archive require force=true; \
             for non-force safe cleanup preflight use GET /control/agents/{agent_id}/cleanup-preflight",
        ));
    }

    if let Some(expected_incarnation) = request.expected_incarnation {
        // Shared safe cleanup admission (#4770 rule 1): same admission,
        // persistent job, and idempotency as the `DeleteAgent` tool entry.
        // Control-plane authentication authorizes the request; the declared
        // caller context only feeds the advisory mismatch warning.
        let (identity, job, created, caller_supervision_warning) = state
            .host
            .begin_control_plane_agent_cleanup(
                &agent_id,
                expected_incarnation,
                "authenticated_operator_control",
                declared_caller,
            )
            .await
            .map_err(agent_access_error)?;
        return Ok(Json(AgentDeletionResponse {
            resources: state
                .host
                .runtime_db()
                .deletion_resource_counts(&job.deletion_id)
                .map_err(error_response)?,
            ok: true,
            created,
            identity: crate::types::AgentIdentityView::from_record(
                &identity,
                &state.host.config().default_agent_id,
            ),
            job,
            caller_supervision_warning,
        })
        .into_response());
    }
    let (identity, job, created) = state
        .host
        .begin_public_agent_deletion_with_archive(
            &agent_id,
            request.cascade_supervised_children,
            "authenticated_operator_control",
            request.archive,
        )
        .await
        .map_err(agent_access_error)?;
    Ok(Json(AgentDeletionResponse {
        resources: state
            .host
            .runtime_db()
            .deletion_resource_counts(&job.deletion_id)
            .map_err(error_response)?,
        ok: true,
        created,
        identity: crate::types::AgentIdentityView::from_record(
            &identity,
            &state.host.config().default_agent_id,
        ),
        job,
        caller_supervision_warning: None,
    })
    .into_response())
}

/// Read a durable deletion record by `deletion_id`, including its
/// `agent_force_delete_requested` audit, linked terminal status, recovery
/// decisions, and resource counts (#5575).
pub async fn agent_deletion_record(
    Path(deletion_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let Some(record) = state
        .host
        .operator_agent_deletion_record(&deletion_id)
        .map_err(agent_access_error)?
    else {
        return Err(not_found(format!(
            "deletion record `{deletion_id}` not found"
        )));
    };
    Ok(Json(AgentDeletionRecordResponse { ok: true, record }))
}

pub async fn agent_deletion_status(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let (identity, job) = state
        .host
        .operator_agent_deletion_status(&agent_id)
        .map_err(agent_access_error)?;
    Ok(Json(AgentDeletionStatusResponse {
        resources: job
            .as_ref()
            .map(|job| {
                state
                    .host
                    .runtime_db()
                    .deletion_resource_counts(&job.deletion_id)
            })
            .transpose()
            .map_err(error_response)?
            .flatten(),
        identity: crate::types::AgentIdentityView::from_record(
            &identity,
            &state.host.config().default_agent_id,
        ),
        job,
    }))
}

fn require_resource_operator(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<(), (StatusCode, Json<Value>)> {
    let admission =
        super::control_admission(headers, state).map_err(authentication_error_response)?;
    if matches!(admission, super::ControlAdmission::Local) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error":"authenticated operator required"})),
        ));
    }
    declared_control_caller(headers)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceQuery {
    deletion_id: Option<String>,
    incarnation: Option<u64>,
    #[serde(default)]
    include_incomplete: Option<bool>,
    execution_root_id: Option<String>,
}

pub async fn deletion_resources(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ResourceQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    require_resource_operator(&headers, &state)?;
    let original = match (query.deletion_id.as_deref(), query.incarnation) {
        (None, None) => None,
        (Some(id), Some(n)) if !id.is_empty() => Some((id, n)),
        _ => return Err(bad_request("provide both deletion_id and incarnation")),
    };
    let execution_root_id = match query.execution_root_id.as_deref() {
        None => None,
        Some(root) if !root.is_empty() => Some(root),
        Some(_) => return Err(bad_request("execution_root_id must not be empty")),
    };
    let filter = crate::deletion::DeletionResourcesFilter {
        original,
        include_incomplete: query.include_incomplete.unwrap_or(false),
        execution_root_id,
    };
    Ok(Json(
        state
            .host
            .operator_deletion_resources_filtered(&filter)
            .map_err(error_response)?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeletionPolicyMigrationPreflightQuery {
    pub expected_incarnation: u64,
    pub deletion_id: String,
    pub target_policy_version: Option<u32>,
}

/// Read-only preflight for explicit deletion handoff policy migration
/// (`policy_version 1 -> 2`) on a paused pre-handoff Workspace job (#5602).
pub async fn preflight_deletion_policy_migration(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    query: Result<
        Query<DeletionPolicyMigrationPreflightQuery>,
        axum::extract::rejection::QueryRejection,
    >,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let Query(query) = query.map_err(|_| {
        http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new(
                "invalid_argument",
                "expected_incarnation and deletion_id query parameters are required; unknown query fields are not allowed",
            ),
        )
    })?;
    if query.deletion_id.trim().is_empty() {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("invalid_argument", "deletion_id must not be empty"),
        ));
    }
    let preflight = state
        .host
        .preflight_deletion_policy_migration(
            &agent_id,
            query.expected_incarnation,
            &query.deletion_id,
            query.target_policy_version,
        )
        .await
        .map_err(agent_access_error)?;
    Ok(Json(DeletionPolicyMigrationPreflightResponse {
        ok: true,
        preflight,
    }))
}

pub async fn retry_deletion_resource(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<holon_client::wire::RetryDeletionResource>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    require_resource_operator(&headers, &state)?;
    if !state
        .host
        .retry_deletion_resource(&request)
        .map_err(error_response)?
    {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error":"stale or ineligible resource; inspect the original deletion"})),
        ));
    }
    Ok((StatusCode::ACCEPTED, Json(json!({"accepted":true}))))
}

#[derive(Debug, Default, Deserialize)]
pub struct AgentDeletionListQuery {
    pub status: Option<String>,
}

/// List deletion jobs parked in `needs_attention` for operator triage (#4711).
/// The `status` filter currently accepts only `needs_attention`; any other
/// value is rejected so the surface does not widen silently. Resolution stays
/// on the per-agent resolve endpoint.
pub async fn list_agent_deletions(
    Query(query): Query<AgentDeletionListQuery>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    match query.status.as_deref() {
        None | Some("needs_attention") => {}
        Some(other) => {
            return Err(bad_request(format!(
                "unsupported agent deletion status filter `{other}`; only `needs_attention` is supported"
            )));
        }
    }
    let deletions = state
        .host
        .operator_agent_deletions_needing_attention()
        .map_err(agent_access_error)?;
    Ok(Json(AgentDeletionListResponse {
        ok: true,
        deletions,
    }))
}

/// List the pending ACP permission and elicitation requests for one agent.
///
/// A loaded agent with no resident ACP turn returns an empty list. A sleeping
/// agent is not woken just to answer an operator query.
pub async fn list_acp_interactions(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let interactions = match state
        .host
        .try_get_operator_loaded_runtime(&agent_id)
        .await
        .map_err(agent_access_error)?
    {
        Some(runtime) => runtime.pending_acp_interactions().await,
        None => Vec::new(),
    };
    Ok(Json(json!({
        "agent_id": agent_id,
        "interactions": interactions,
    })))
}

/// Resolve one pending ACP interaction with an operator decision or form
/// answer. The request is rejected when the interaction is unknown or already
/// settled; a late answer never grants authority after the timeout fallback.
pub async fn resolve_acp_interaction(
    Path((agent_id, interaction_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let Some(runtime) = state
        .host
        .try_get_operator_loaded_runtime(&agent_id)
        .await
        .map_err(agent_access_error)?
    else {
        return Err(not_found(format!(
            "agent `{agent_id}` has no loaded ACP interaction"
        )));
    };
    match runtime
        .resolve_acp_interaction_decision(&interaction_id, &body)
        .await
    {
        Ok(AcpInteractionOutcome::Resolved) => Ok(Json(json!({
            "agent_id": agent_id,
            "interaction_id": interaction_id,
            "resolved": true,
        }))),
        Ok(AcpInteractionOutcome::AlreadySettled(reason)) => Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "ACP interaction `{interaction_id}` is already settled ({reason})"
                ),
                "interaction_id": interaction_id,
                "settled_reason": reason,
            })),
        )),
        Ok(AcpInteractionOutcome::Unknown) => Err(not_found(format!(
            "no pending ACP interaction `{interaction_id}`"
        ))),
        Err(error) => Err(bad_request(error.to_string())),
    }
}

/// Operator-scoped resolution for a stopped deletion job.
///
/// Abandon restores Active. Quarantine preserves a checkout and continues
/// deletion. This control-plane decision is not exposed as an agent tool.
pub async fn resolve_agent_deletion(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ResolveAgentDeletionRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let admission =
        super::control_admission(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let operator = operator_principal(admission);
    let (identity, job, cleanup) = state
        .host
        .resolve_agent_deletion(&agent_id, request.decision, &operator)
        .await
        .map_err(agent_access_error)?;
    Ok(Json(AgentDeletionResolveResponse {
        ok: true,
        identity: crate::types::AgentIdentityView::from_record(
            &identity,
            &state.host.config().default_agent_id,
        ),
        job,
        cleanup,
    }))
}

fn operator_principal(admission: super::ControlAdmission) -> String {
    match admission {
        super::ControlAdmission::TrustedLocal => "trusted_local_operator".to_owned(),
        super::ControlAdmission::Local => "local_control".to_owned(),
        super::ControlAdmission::StaticToken => "static_control_operator".to_owned(),
        super::ControlAdmission::Session(id) => format!("user:{id}"),
    }
}

#[derive(Debug, Default, Deserialize)]
struct RetryQuarantineRequest {
    #[serde(default)]
    expected_incarnation: Option<u64>,
}

/// Retry one agent without bypassing the constructor or evidence validation.
/// Accepts an optional JSON body `{"expected_incarnation": <u64>}` to pin
/// the target incarnation explicitly (#5593).
pub async fn retry_constructor_quarantine(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let expected_incarnation = if body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        serde_json::from_slice::<Option<RetryQuarantineRequest>>(&body)
            .map_err(|err| bad_request(format!("invalid quarantine retry request body: {err}")))?
            .and_then(|request| request.expected_incarnation)
    };
    let incarnation = state
        .host
        .retry_quarantine_for_incarnation(&agent_id, expected_incarnation)
        .await
        .map_err(agent_access_error)?;
    Ok(Json(serde_json::json!({
        "status": "recovered",
        "agent_id": agent_id,
        "incarnation": incarnation,
    })))
}

pub async fn queue_dispositions(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<holon_client::wire::QueueDispositionsQuery>,
) -> Result<Json<holon_client::wire::QueueDispositionsPage>, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    query.cursor_position().map_err(bad_request)?;
    let result = tokio::task::spawn_blocking(move || {
        state
            .host
            .runtime_db()
            .queue_dispositions(&agent_id, &query)
    })
    .await
    .map_err(|err| error_response(err.into()))?
    .map_err(error_response)?;
    result
        .map(Json)
        .ok_or_else(|| not_found("queue disposition scope not found"))
}

pub async fn acknowledge_queue_dead_letter(
    Path((agent_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<holon_client::wire::AckDeadLetterRequest>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let found = tokio::task::spawn_blocking(move || {
        state.host.runtime_db().acknowledge_queue_dead_letter(
            &agent_id,
            request.identity_incarnation,
            &message_id,
            chrono::Utc::now(),
        )
    })
    .await
    .map_err(|err| error_response(err.into()))?
    .map_err(error_response)?;
    if !found {
        return Err(not_found("dead letter not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn control(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ControlRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class;
    let action = request.action.clone();
    let runtime = state
        .host
        .control_public_agent(&agent_id, action.clone())
        .await
        .map_err(agent_access_error)?;
    let boundary = current_boundary_metadata(&runtime)
        .await
        .map_err(error_response)?;
    runtime
        .append_audit_event(
            "control_request_admitted",
            json!({
                "target_agent_id": agent_id,
                "action": action,
                "admission_context": admission_context,
                "provided_trust": provided_trust,
                "boundary": boundary,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn abort_current_run(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<AbortCurrentRunRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let mode = match request.mode.as_deref().unwrap_or("stop_after_abort") {
        "stop_after_abort" => CurrentRunAbortMode::StopAfterAbort,
        "idle_after_abort" => CurrentRunAbortMode::IdleAfterAbort,
        "pause_after_abort" => CurrentRunAbortMode::StopAfterAbort,
        other => {
            return Err(bad_request(format!(
                "unsupported abort mode {other}; expected stop_after_abort, idle_after_abort, or deprecated alias pause_after_abort"
            )));
        }
    };
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class.clone();
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let outcome = runtime
        .abort_current_run(CurrentRunAbortRequest {
            run_id: request.run_id.clone(),
            mode,
        })
        .await
        .map_err(abort_error_response)?;
    if matches!(mode, CurrentRunAbortMode::StopAfterAbort) {
        let _ = state.host.evict_agent_mcp_sessions(&agent_id).await;
    }
    Ok(Json(json!({
        "ok": true,
        "aborted": true,
        "agent_id": outcome.agent_id,
        "run_id": outcome.run_id,
        "mode": outcome.mode.as_str(),
        "admission_context": admission_context,
        "provided_trust": provided_trust,
    })))
}

pub async fn list_workspaces(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<WorkspaceListQuery>,
) -> Result<Json<WorkspaceListResponse>, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let caller = declared_control_caller(&headers)?;
    let target = query.agent.as_deref();
    if query.all && target.is_some() {
        return Err(bad_request("--agent and --all cannot be used together"));
    }
    if target.is_some_and(|id| id.trim().is_empty()) {
        return Err(bad_request("--agent requires a non-empty agent ID"));
    }
    let agent_id = if query.all { None } else { target.or(caller) };
    let (mut entries, active_id) = if query.all {
        (
            state.host.workspace_entries().map_err(error_response)?,
            None,
        )
    } else {
        let agent_id = agent_id
            .ok_or_else(|| bad_request("no current agent; select --agent <id> or --all"))?;
        state
            .host
            .agent_workspace_bindings(agent_id)
            .await
            .map_err(agent_access_error)?
    };
    entries.sort_by(|left, right| left.workspace_id.cmp(&right.workspace_id));
    entries.dedup_by(|left, right| left.workspace_id == right.workspace_id);
    Ok(Json(WorkspaceListResponse {
        agent_id: agent_id.map(str::to_owned),
        workspaces: entries
            .into_iter()
            .map(|entry| WorkspaceListEntry {
                active: active_id.as_deref() == Some(entry.workspace_id.as_str()),
                workspace_id: entry.workspace_id,
                workspace_anchor: entry.workspace_anchor,
                workspace_alias: entry.workspace_alias,
                repo_name: entry.repo_name,
            })
            .collect(),
    }))
}

pub async fn repair_workspace(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RepairWorkspaceRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    if !std::path::Path::new(&request.path).is_absolute() {
        return Err(bad_request("workspace repair requires an absolute path"));
    }
    let report = tokio::task::spawn_blocking(move || {
        state
            .host
            .repair_workspace(std::path::Path::new(&request.path))
    })
    .await
    .map_err(|error| error_response(anyhow::anyhow!("workspace repair task failed: {error}")))?
    .map_err(error_response)?;
    Ok(Json(report))
}

pub async fn attach_workspace(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<AttachWorkspaceRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class;
    let workspace = state
        .host
        .ensure_workspace_entry(std::path::PathBuf::from(&request.path))
        .map_err(error_response)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let boundary = current_boundary_metadata(&runtime)
        .await
        .map_err(error_response)?;
    runtime
        .attach_workspace(&workspace)
        .await
        .map_err(error_response)?;
    runtime
        .append_audit_event(
            "workspace_attach_requested",
            json!({
                "target_agent_id": agent_id,
                "workspace_id": workspace.workspace_id,
                "admission_context": admission_context,
                "provided_trust": provided_trust,
                "boundary": boundary,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "workspace_id": workspace.workspace_id,
        "workspace_anchor": workspace.workspace_anchor,
    })))
}

pub async fn exit_workspace(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ExitWorkspaceRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let admission =
        super::control_admission(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    if request.confirm_agent_home_recovery {
        let operator = operator_principal(admission);
        let status = state
            .host
            .confirm_operator_agent_home_recovery(&agent_id, operator)
            .await
            .map_err(agent_access_error)?;
        return Ok(Json(json!({
            "ok": true,
            "agent_id": agent_id,
            "recovery_status": status,
        })));
    }
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let boundary = current_boundary_metadata(&runtime)
        .await
        .map_err(error_response)?;
    runtime.exit_workspace().await.map_err(error_response)?;
    runtime
        .append_audit_event(
            "workspace_exit_requested",
            json!({
                "target_agent_id": agent_id,
                "admission_context": admission_context,
                "provided_trust": provided_trust,
                "boundary": boundary,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
    })))
}

pub async fn detach_workspace(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<DetachWorkspaceRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class;
    let workspace_id = request.workspace_id.trim().to_string();
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let boundary = current_boundary_metadata(&runtime)
        .await
        .map_err(error_response)?;
    runtime
        .detach_workspace(&workspace_id)
        .await
        .map_err(error_response)?;
    runtime
        .append_audit_event(
            "workspace_detach_requested",
            json!({
                "target_agent_id": agent_id,
                "workspace_id": workspace_id,
                "admission_context": admission_context,
                "provided_trust": provided_trust,
                "boundary": boundary,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "workspace_id": workspace_id,
    })))
}

pub async fn get_agent_timezone(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let timezone = runtime
        .current_time_timezone()
        .await
        .map_err(error_response)?;
    Ok(Json(
        json!({"agent_id": agent_id, "effective_timezone": timezone.name()}),
    ))
}

pub async fn set_agent_timezone(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<SetAgentTimezoneRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class;
    crate::prompt::time::parse_timezone(&request.timezone)
        .map_err(|err| bad_request(err.to_string()))?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let agent = runtime
        .set_timezone_override(Some(request.timezone))
        .await
        .map_err(error_response)?;
    let timezone = runtime
        .current_time_timezone()
        .await
        .map_err(error_response)?;
    runtime
        .append_audit_event(
            "agent_timezone_set",
            json!({
                "target_agent_id": agent_id,
                "timezone_override": agent.timezone_override,
                "effective_timezone": timezone.name(),
                "admission_context": admission_context,
                "provided_trust": provided_trust,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(
        json!({"ok": true, "agent_id": agent_id, "timezone_override": agent.timezone_override, "effective_timezone": timezone.name()}),
    ))
}

pub async fn clear_agent_timezone(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ClearAgentTimezoneRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let admission_context = control_admission_context(&state);
    let provided_trust = request.authority_class;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    runtime
        .set_timezone_override(None)
        .await
        .map_err(error_response)?;
    let timezone = runtime
        .current_time_timezone()
        .await
        .map_err(error_response)?;
    runtime
        .append_audit_event(
            "agent_timezone_cleared",
            json!({
                "target_agent_id": agent_id,
                "timezone_override": null,
                "effective_timezone": timezone.name(),
                "admission_context": admission_context,
                "provided_trust": provided_trust,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(
        json!({"ok": true, "agent_id": agent_id, "timezone_override": null, "effective_timezone": timezone.name()}),
    ))
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AcpModelClearTarget {
    All,
    Model,
    ThinkingLevel,
}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SetAgentAcpModelRequest {
    Set {
        #[serde(default)]
        model_id: Option<String>,
        #[serde(default)]
        thinking_level: Option<String>,
    },
    Clear {
        #[serde(default)]
        target: Option<AcpModelClearTarget>,
    },
}

pub(super) async fn set_agent_acp_model(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<SetAgentAcpModelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    use holon_runtime::runtime::{AcpModelFieldUpdate, AcpModelRequestPatch};
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let patch = match request {
        SetAgentAcpModelRequest::Set {
            model_id,
            thinking_level,
        } => {
            if model_id.is_none() && thinking_level.is_none() {
                return Err(bad_request(
                    "at least one of model_id or thinking_level is required",
                ));
            }
            let model = match model_id {
                Some(model_id) => {
                    if model_id.is_empty()
                        || model_id.trim() != model_id
                        || model_id.chars().any(char::is_control)
                    {
                        return Err(bad_request("model_id must be a non-empty harness model ID"));
                    }
                    AcpModelFieldUpdate::Set(model_id)
                }
                None => AcpModelFieldUpdate::Keep,
            };
            let thinking_level = match thinking_level {
                Some(level) => {
                    if level.is_empty()
                        || level.trim() != level
                        || level.chars().any(char::is_control)
                    {
                        return Err(bad_request(
                            "thinking_level must be a non-empty thinking level value",
                        ));
                    }
                    AcpModelFieldUpdate::Set(level)
                }
                None => AcpModelFieldUpdate::Keep,
            };
            AcpModelRequestPatch {
                model,
                thinking_level,
            }
        }
        SetAgentAcpModelRequest::Clear { target } => {
            match target.unwrap_or(AcpModelClearTarget::Model) {
                AcpModelClearTarget::All => AcpModelRequestPatch {
                    model: AcpModelFieldUpdate::Clear,
                    thinking_level: AcpModelFieldUpdate::Clear,
                },
                AcpModelClearTarget::Model => AcpModelRequestPatch {
                    model: AcpModelFieldUpdate::Clear,
                    thinking_level: AcpModelFieldUpdate::Keep,
                },
                AcpModelClearTarget::ThinkingLevel => AcpModelRequestPatch {
                    model: AcpModelFieldUpdate::Keep,
                    thinking_level: AcpModelFieldUpdate::Clear,
                },
            }
        }
    };
    if !state
        .host
        .set_operator_acp_model_request_patch(&agent_id, patch)
        .await
        .map_err(agent_access_error)?
    {
        return Err(bad_request(
            "model requests are only supported for ACP agents",
        ));
    }
    state.projection_gate.invalidate_agent(&agent_id);
    Ok(Json(json!({"ok": true, "agent_id": agent_id})))
}

pub(super) async fn refresh_agent_acp_models(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    declared_control_caller(&headers)?;
    let outcome = state
        .host
        .refresh_operator_acp_model_choices(&agent_id)
        .await
        .map_err(|error| match error {
            holon_runtime::runtime::AcpModelRefreshError::NotFound { agent_id } => (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("agent `{agent_id}` not found") })),
            ),
            holon_runtime::runtime::AcpModelRefreshError::NotAcpAgent { .. } => {
                bad_request("model refresh is only supported for ACP agents")
            }
            holon_runtime::runtime::AcpModelRefreshError::ProbeFailed { message } => {
                (StatusCode::BAD_GATEWAY, Json(json!({ "error": message })))
            }
            holon_runtime::runtime::AcpModelRefreshError::Runtime(message) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": message })),
            ),
        })?;
    state.projection_gate.invalidate_all();
    Ok(Json(json!({
        "ok": true,
        "agent_id": outcome.agent_id,
        "profile": outcome.profile,
        "choices": outcome.choices,
        "thinking_choices": outcome.thinking_choices,
    })))
}

pub async fn set_agent_model(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<SetAgentModelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let model = ModelRouteRef::parse_compatible(&request.model)
        .map_err(|error| bad_request(error.to_string()))?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    runtime
        .validate_model_override_route(&model)
        .await
        .map_err(|error| bad_request(error.to_string()))?;
    let model_state = runtime
        .set_model_override_with_service_tier(
            model.clone(),
            request.reasoning_effort.clone(),
            request.service_tier,
        )
        .await
        .map_err(agent_model_override_error)?;
    state.projection_gate.invalidate_agent(&agent_id);
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "model": model_state,
    })))
}

pub async fn clear_agent_model(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(_request): ApiJson<ClearAgentModelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let model_state = runtime
        .clear_model_override()
        .await
        .map_err(error_response)?;
    state.projection_gate.invalidate_agent(&agent_id);
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "model": model_state,
    })))
}

pub async fn reset_callback(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    authorize_external_trigger_target(&headers, &state, &agent_id).await?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let capability = runtime
        .reset_external_trigger()
        .await
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "external_trigger_id": capability.external_trigger_id,
        "trigger_url": capability.trigger_url,
        "delivery_mode": capability.delivery_mode,
        "status": capability.status,
    })))
}

/// Optional provenance and default target, never a credential or scope.
/// A malformed declaration is an input error, not an absent caller.
pub(super) fn declared_control_caller(
    headers: &HeaderMap,
) -> Result<Option<&str>, (StatusCode, Json<Value>)> {
    let values = headers.get_all(HOLON_CALLER_AGENT_ID_HEADER);
    let mut values = values.iter();
    let Some(header) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(bad_request(format!(
            "{HOLON_CALLER_AGENT_ID_HEADER} header must not be repeated"
        )));
    }
    let caller = header
        .to_str()
        .map_err(|_| {
            bad_request(format!(
                "{HOLON_CALLER_AGENT_ID_HEADER} header is not valid UTF-8"
            ))
        })?
        .trim();
    if caller.is_empty() {
        return Err(bad_request(format!(
            "{HOLON_CALLER_AGENT_ID_HEADER} header must not be empty"
        )));
    }
    holon_domain::ids::validate_agent_id_format(caller)
        .map_err(|_| bad_request("x-holon-caller-agent-id is not a valid agent id"))?;
    Ok(Some(caller))
}

pub(super) async fn authorize_external_trigger_target(
    headers: &HeaderMap,
    state: &AppState,
    target_agent_id: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    declared_control_caller(headers)?;
    let allowed = state
        .host
        .operator_agent_allows_external_trigger(target_agent_id)
        .await
        .map_err(agent_access_error)?;
    if !allowed {
        return Err(http_error(
            StatusCode::FORBIDDEN,
            HttpErrorEnvelope::new(
                "capability_denied",
                format!(
                    "agent {target_agent_id} capability policy does not allow the ExternalTrigger family"
                ),
            )
            .extension("target_agent_id", target_agent_id),
        ));
    }
    Ok(())
}

pub async fn ensure_external_trigger(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    authorize_external_trigger_target(&headers, &state, &agent_id).await?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let (capability, created) = runtime
        .ensure_control_external_trigger()
        .await
        .map_err(error_response)?;
    Ok((
        [(CACHE_CONTROL, "no-store")],
        Json(ExternalTriggerEnsureResponse {
            ok: true,
            agent_id,
            external_trigger_id: capability.external_trigger_id,
            trigger_url: capability.trigger_url,
            delivery_mode: capability.delivery_mode,
            status: capability.status,
            created,
        }),
    ))
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct ExternalTriggerEnsureResponse {
    ok: bool,
    agent_id: String,
    external_trigger_id: String,
    trigger_url: String,
    delivery_mode: CallbackDeliveryMode,
    status: ExternalTriggerStatus,
    created: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalTriggerRevokeRequest {
    pub external_trigger_id: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct ExternalTriggerRevokeResponse {
    ok: bool,
    agent_id: String,
    revoked: Option<ExternalTriggerMetadata>,
}

pub async fn revoke_external_trigger(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    request: AxumRequest<Body>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(request.headers(), &state).map_err(authentication_error_response)?;
    authorize_external_trigger_target(request.headers(), &state, &agent_id).await?;
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 16 * 1024)
        .await
        .map_err(|_| bad_request("external trigger revoke request body could not be read"))?;
    let request = if body.is_empty() {
        ExternalTriggerRevokeRequest::default()
    } else {
        let ApiJson(request) =
            ApiJson::from_request(AxumRequest::from_parts(parts, Body::from(body)), &state).await?;
        request
    };
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let revoked = runtime
        .revoke_control_external_trigger(request.external_trigger_id.as_deref())
        .await
        .map_err(error_response)?;
    if let (None, Some(external_trigger_id)) = (&revoked, request.external_trigger_id) {
        return Err(not_found(format!(
            "external trigger {external_trigger_id} not found"
        )));
    }
    Ok(Json(ExternalTriggerRevokeResponse {
        ok: true,
        agent_id,
        revoked: revoked.as_ref().map(ExternalTriggerMetadata::from),
    }))
}

const EXTERNAL_TRIGGER_FINGERPRINT_LEN: usize = 16;
const EXTERNAL_TRIGGER_DEFAULT_PAGE: usize = 20;
const EXTERNAL_TRIGGER_MAX_PAGE: usize = 100;

#[derive(Serialize, JsonSchema)]
struct ExternalTriggerMetadata {
    external_trigger_id: String,
    delivery_mode: CallbackDeliveryMode,
    status: ExternalTriggerStatus,
    created_at: chrono::DateTime<chrono::Utc>,
    revoked_at: Option<chrono::DateTime<chrono::Utc>>,
    token_fingerprint: String,
}

impl From<&ExternalTriggerRecord> for ExternalTriggerMetadata {
    fn from(record: &ExternalTriggerRecord) -> Self {
        Self {
            external_trigger_id: record.external_trigger_id.clone(),
            delivery_mode: record.delivery_mode.clone(),
            status: record.status.clone(),
            created_at: record.created_at,
            revoked_at: record.revoked_at,
            token_fingerprint: external_trigger_fingerprint(&record.token_hash),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct ExternalTriggerListResponse {
    items: Vec<ExternalTriggerMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
    callback_base_url_is_loopback: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct ExternalTriggerListQuery {
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub fingerprint: Option<String>,
}

enum ExternalTriggerRevealDecision {
    Reveal { token: String },
    TriggerNotActive,
    TokenUnavailable,
}

fn evaluate_external_trigger_reveal(
    record: &crate::types::ExternalTriggerRecord,
) -> ExternalTriggerRevealDecision {
    use crate::types::ExternalTriggerStatus;
    if record.status != ExternalTriggerStatus::Active {
        return ExternalTriggerRevealDecision::TriggerNotActive;
    }
    let Some(token) = record
        .token
        .as_deref()
        .filter(|token| !token.is_empty())
        .map(ToString::to_string)
    else {
        return ExternalTriggerRevealDecision::TokenUnavailable;
    };
    if !crate::callbacks::callback_token_hash_matches(&token, &record.token_hash) {
        return ExternalTriggerRevealDecision::TokenUnavailable;
    }
    ExternalTriggerRevealDecision::Reveal { token }
}

fn external_trigger_fingerprint(token_hash: &str) -> String {
    token_hash
        .chars()
        .take(EXTERNAL_TRIGGER_FINGERPRINT_LEN)
        .collect()
}

fn encode_external_trigger_cursor(created_at: &str, external_trigger_id: &str) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as CURSOR_ENGINE;
    let payload = json!({ "c": created_at, "t": external_trigger_id });
    CURSOR_ENGINE.encode(payload.to_string().as_bytes())
}

fn decode_external_trigger_cursor(cursor: &str) -> Option<(String, String)> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as CURSOR_ENGINE;
    let decoded = CURSOR_ENGINE.decode(cursor.as_bytes()).ok()?;
    let value = serde_json::from_slice::<Value>(&decoded).ok()?;
    let created_at = value.get("c")?.as_str()?.to_string();
    let external_trigger_id = value.get("t")?.as_str()?.to_string();
    if created_at.is_empty() || external_trigger_id.is_empty() {
        return None;
    }
    Some((created_at, external_trigger_id))
}

pub async fn list_external_triggers(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ExternalTriggerListQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    authorize_external_trigger_target(&headers, &state, &agent_id).await?;
    state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let limit = match query.limit {
        None => EXTERNAL_TRIGGER_DEFAULT_PAGE,
        Some(limit) if (1..=EXTERNAL_TRIGGER_MAX_PAGE).contains(&limit) => limit,
        Some(_) => {
            return Err(bad_request(format!(
                "limit must be between 1 and {EXTERNAL_TRIGGER_MAX_PAGE}"
            )));
        }
    };
    let fingerprint = match query.fingerprint.as_deref() {
        None => None,
        Some(value)
            if value.len() == EXTERNAL_TRIGGER_FINGERPRINT_LEN
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) =>
        {
            Some(value.to_string())
        }
        Some(_) => {
            return Err(bad_request(
                "fingerprint must be 16 lowercase hex characters",
            ));
        }
    };
    let before = match query.cursor.as_deref() {
        None => None,
        Some(cursor) => decode_external_trigger_cursor(cursor),
    };
    let cursor = match (&query.cursor, &before) {
        (Some(_), None) => return Err(bad_request("invalid cursor")),
        _ => before,
    };
    let mut page = state
        .host
        .runtime_db()
        .external_triggers()
        .retained_page_for_agent(
            &agent_id,
            fingerprint.as_deref(),
            cursor.as_ref().map(|(created_at, external_trigger_id)| {
                (created_at.as_str(), external_trigger_id.as_str())
            }),
            limit.saturating_add(1),
        )
        .map_err(error_response)?;
    let has_more = page.len() > limit;
    page.truncate(limit);
    let next_cursor = page
        .last()
        .filter(|_| has_more)
        .map(|(record, created_at)| {
            encode_external_trigger_cursor(created_at, &record.external_trigger_id)
        });
    Ok(Json(ExternalTriggerListResponse {
        items: page.iter().map(|(record, _)| record.into()).collect(),
        next_cursor,
        callback_base_url_is_loopback: crate::callbacks::callback_base_url_is_loopback(
            &state.host.config().callback_base_url,
        ),
    }))
}

pub async fn reveal_external_trigger(
    Path((agent_id, external_trigger_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let record = state
        .host
        .runtime_db()
        .external_triggers()
        .for_agent_and_id(&agent_id, &external_trigger_id)
        .map_err(error_response)?
        .ok_or_else(|| not_found(format!("external trigger {external_trigger_id} not found")))?;
    match evaluate_external_trigger_reveal(&record) {
        ExternalTriggerRevealDecision::TriggerNotActive => Err(http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "trigger_not_active",
                format!("external trigger {external_trigger_id} is revoked"),
            )
            .extension("external_trigger_id", external_trigger_id.as_str()),
        )),
        ExternalTriggerRevealDecision::TokenUnavailable => Err(http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "token_unavailable",
                format!("external trigger {external_trigger_id} has no safely readable token"),
            )
            .extension("external_trigger_id", external_trigger_id.as_str()),
        )),
        ExternalTriggerRevealDecision::Reveal { token } => {
            let trigger_url = crate::callbacks::build_callback_url(
                &state.host.config().callback_base_url,
                &record.delivery_mode,
                &token,
            );
            Ok((
                [(CACHE_CONTROL, "no-store")],
                Json(json!({
                    "external_trigger_id": record.external_trigger_id,
                    "delivery_mode": record.delivery_mode,
                    "token": token,
                    "trigger_url": trigger_url,
                })),
            ))
        }
    }
}

pub async fn control_prompt(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    axum::Extension(limits): axum::Extension<ApiPromptConfigFile>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ControlPromptRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let actor = control_actor(&headers, &state).map_err(authentication_error_response)?;
    let runtime = state
        .host
        .get_agent_for_operator_prompt(&agent_id)
        .await
        .map_err(|error| control_prompt_activation_error(&agent_id, error))?;
    let target_incarnation = runtime.instance_incarnation();
    let client_request_id = request
        .client_request_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    if request.client_request_id.is_some() && client_request_id.is_none() {
        return Err(bad_request("client_request_id must not be empty"));
    }
    if client_request_id
        .as_ref()
        .is_some_and(|value| value.len() > 200)
    {
        return Err(bad_request("client_request_id must not exceed 200 bytes"));
    }
    let work_item_id = request.work_item_id.clone().and_then(non_empty_opt);
    let expected_incarnation = request.expected_incarnation;
    let semantic_content = serde_json::to_value(&request)
        .map_err(anyhow::Error::from)
        .map_err(error_response)?;
    let caption_utf8_bytes = request.text.len();
    let materialized = control_prompt_text_with_attachments(
        &runtime.agent_home(),
        request,
        limits.attachment_max_bytes(),
    )
    .map_err(|err| bad_request(err.to_string()))?;
    let text = materialized.text;
    let created_attachment_paths = materialized.created_paths;
    let materialized_attachments = materialized.attachments;
    let admission_context = control_admission_context(&state);

    // Even without a client key, use canonical operator policy/lifecycle admission.
    let delivery_key = client_request_id
        .clone()
        .unwrap_or_else(crate::ids::message_id);
    let caller_principal = actor.principal_id();
    let preparation = crate::runtime::AgentMessageDeliveryService::prepare_operator_control_prompt(
        crate::types::AgentMessageSendRequest {
            target_agent_id: agent_id.clone(),
            content: MessageBody::Json {
                value: semantic_content,
            },
            client_idempotency_key: delivery_key,
            correlation_id: None,
            causation_id: None,
            requested_priority: Some(Priority::Interject),
            forward: false,
            reply_context_id: None,
        },
        crate::types::AgentMessageCallerContext {
            caller_principal,
            caller_agent_id: None,
            principal_kind: crate::types::AgentMessagePrincipalKind::Operator,
            route: "operator_control".into(),
            origin: actor.operator_origin(),
            authority_class: AuthorityClass::OperatorInstruction,
            delivery_surface: MessageDeliverySurface::HttpControlPrompt,
            admission_context,
            current_turn_id: None,
            current_task_id: None,
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        },
        expected_incarnation,
        text,
        work_item_id,
        client_request_id.clone(),
        caption_utf8_bytes,
        materialized_attachments,
    );
    let prepared = match preparation {
        Ok(prepared) => prepared,
        Err(error) => {
            remove_materialized_control_prompt_attachments(&created_attachment_paths);
            return Err(bad_request(error.to_string()));
        }
    };
    let delivery_id = prepared.delivery_id().to_owned();
    let delivery = runtime
        .agent_message_delivery_service()
        .deliver(&prepared)
        .await;
    let receipt = match delivery {
        Ok(receipt) => receipt,
        Err(error) => {
            return control_prompt_delivery_error(
                &runtime,
                &agent_id,
                target_incarnation,
                expected_incarnation,
                client_request_id,
                &delivery_id,
                &created_attachment_paths,
                error,
            );
        }
    };
    if receipt.outcome != crate::types::AgentMessageDeliveryOutcome::Accepted {
        cleanup_unreferenced_control_prompt_attachments(
            &runtime,
            Some(&delivery_id),
            &created_attachment_paths,
        );
        return Err(control_prompt_rejection_response(
            &agent_id,
            receipt.rejection_code,
            Some(target_incarnation),
            Some(&delivery_id),
        ));
    }
    let message_id = receipt.message_id.ok_or_else(|| {
        error_response_with_context(
            anyhow!("accepted prompt receipt omitted message_id"),
            "admission",
            Some(HttpErrorCommitState::Committed),
            Some(&agent_id),
            Some(target_incarnation),
            Some(&delivery_id),
        )
    })?;
    Ok(Json(EnqueueResponse {
        ok: true,
        agent_id,
        message_id,
        disposition: client_request_id.map(|_| {
            if receipt.idempotent_replay {
                "duplicate".into()
            } else {
                "accepted".into()
            }
        }),
    }))
}

fn control_prompt_activation_error(
    agent_id: &str,
    error: PublicAgentError,
) -> (StatusCode, Json<Value>) {
    use crate::runtime::{
        mutation_owner::MutationOwnerError, RuntimeMutationIdentityRetired,
        StateMutationPostCommitError, StateMutationReconcileUnknownError,
    };

    match error {
        PublicAgentError::ShuttingDown => {
            let response = http_error(
                StatusCode::SERVICE_UNAVAILABLE,
                HttpErrorEnvelope::new("runtime_shutting_down", "runtime is shutting down")
                    .domain(RuntimeErrorDomain::Runtime)
                    .retryable(true),
            );
            holon_server::error::record_http_error_metadata(
                HttpServerErrorMetadata::new(
                    "activation",
                    RuntimeErrorDomain::Runtime,
                    "runtime_shutting_down",
                    true,
                    HttpErrorCommitState::DefinitelyNotCommitted,
                )
                .with_agent_id(agent_id),
            );
            response
        }
        PublicAgentError::Runtime(error) => {
            use crate::runtime_db::{persistence_certainty, PersistenceCertainty};

            // Activation runs before this prompt is submitted; an activation or
            // prior transaction's commit must never be treated as acceptance of
            // this prompt request.
            if let Some(post_commit) = error
                .chain()
                .find_map(|source| source.downcast_ref::<StateMutationPostCommitError>())
            {
                if post_commit.recoverable_derived_publication {
                    let response = http_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        HttpErrorEnvelope::new(
                            "agent_reconciliation_pending",
                            "target agent is awaiting reconciliation of a prior mutation",
                        )
                        .domain(RuntimeErrorDomain::Runtime)
                        .retryable(true)
                        .context("stage", "activation")
                        .context("commit_state", "definitely_not_committed")
                        .hint("retry after reconciliation completes"),
                    );
                    holon_server::error::record_http_error_metadata(
                        HttpServerErrorMetadata::new(
                            "activation",
                            RuntimeErrorDomain::Runtime,
                            "agent_reconciliation_pending",
                            true,
                            HttpErrorCommitState::DefinitelyNotCommitted,
                        )
                        .with_agent_id(agent_id)
                        .with_identity_incarnation(post_commit.scope.identity_incarnation),
                    );
                    return response;
                }
                let code = if post_commit.invariant_violated || post_commit.cross_scope_detected {
                    "runtime_invariant_violation"
                } else {
                    "runtime_post_commit_publication_failed"
                };
                let response = http_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    HttpErrorEnvelope::new(
                        code,
                        "agent activation failed after a prior commit invariant or publication error",
                    )
                    .domain(RuntimeErrorDomain::Runtime)
                    .retryable(false)
                    .context("stage", "activation")
                    .context("commit_state", "definitely_not_committed"),
                );
                holon_server::error::record_http_error_metadata(
                    HttpServerErrorMetadata::new(
                        "activation",
                        RuntimeErrorDomain::Runtime,
                        code,
                        false,
                        HttpErrorCommitState::DefinitelyNotCommitted,
                    )
                    .with_agent_id(agent_id)
                    .with_identity_incarnation(post_commit.scope.identity_incarnation),
                );
                return response;
            }
            if let Some(unknown) = error
                .chain()
                .find_map(|source| source.downcast_ref::<StateMutationReconcileUnknownError>())
            {
                let response = http_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    HttpErrorEnvelope::new(
                        "runtime_commit_outcome_unknown",
                        "prior runtime mutation commit outcome is unknown",
                    )
                    .domain(RuntimeErrorDomain::Runtime)
                    .retryable(false)
                    .context("stage", "activation")
                    .context("commit_state", "definitely_not_committed")
                    .context("prior_commit_state", "unknown"),
                );
                holon_server::error::record_http_error_metadata(
                    HttpServerErrorMetadata::new(
                        "activation",
                        RuntimeErrorDomain::Runtime,
                        "runtime_commit_outcome_unknown",
                        false,
                        HttpErrorCommitState::DefinitelyNotCommitted,
                    )
                    .with_agent_id(agent_id)
                    .with_identity_incarnation(unknown.key.identity_incarnation),
                );
                return response;
            }
            if persistence_certainty(&error) == Some(PersistenceCertainty::Indeterminate) {
                return error_response_with_context(
                    error,
                    "activation",
                    Some(HttpErrorCommitState::DefinitelyNotCommitted),
                    Some(agent_id),
                    None,
                    None,
                );
            }
            if let Some(retired) = error
                .chain()
                .find_map(|source| source.downcast_ref::<RuntimeMutationIdentityRetired>())
            {
                return http_error(
                    StatusCode::CONFLICT,
                    HttpErrorEnvelope::new(
                        "agent_incarnation_mismatch",
                        "target agent identity changed; reload the conversation",
                    )
                    .domain(RuntimeErrorDomain::Conflict)
                    .retryable(false)
                    .extension("expected_incarnation", retired.expected_incarnation)
                    .extension("actual_incarnation", retired.actual_incarnation),
                );
            }
            if let Some(runtime_err) = error
                .chain()
                .find_map(|source| source.downcast_ref::<crate::runtime_error::RuntimeError>())
                .filter(|err| err.descriptor().code == "agent_incarnation_mismatch")
            {
                return http_error(
                    StatusCode::CONFLICT,
                    HttpErrorEnvelope::new(
                        "agent_incarnation_mismatch",
                        runtime_err.descriptor().operator_message.clone(),
                    )
                    .domain(RuntimeErrorDomain::Conflict)
                    .retryable(false),
                );
            }
            if let Some(owner_error) = error
                .chain()
                .find_map(|source| source.downcast_ref::<MutationOwnerError>())
            {
                return match owner_error {
                    MutationOwnerError::Busy => http_error(
                        StatusCode::CONFLICT,
                        HttpErrorEnvelope::new(
                            "agent_mutation_busy",
                            "target agent mutation owner is temporarily busy",
                        )
                        .domain(RuntimeErrorDomain::Conflict)
                        .retryable(true)
                        .context("stage", "activation")
                        .context("commit_state", "definitely_not_committed")
                        .hint("retry the request"),
                    ),
                    MutationOwnerError::Replaced => http_error(
                        StatusCode::CONFLICT,
                        HttpErrorEnvelope::new(
                            "agent_mutation_owner_replaced",
                            "target agent mutation owner was replaced",
                        )
                        .domain(RuntimeErrorDomain::Conflict)
                        .retryable(true)
                        .context("stage", "activation")
                        .context("commit_state", "definitely_not_committed")
                        .hint("retry the request"),
                    ),
                    MutationOwnerError::NeedsReconcile(key) => {
                        let response = http_error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            HttpErrorEnvelope::new(
                                "agent_reconciliation_pending",
                                "target agent is awaiting reconciliation of a prior mutation",
                            )
                            .domain(RuntimeErrorDomain::Runtime)
                            .retryable(true)
                            .context("stage", "activation")
                            .context("commit_state", "definitely_not_committed")
                            .hint("retry after reconciliation completes"),
                        );
                        holon_server::error::record_http_error_metadata(
                            HttpServerErrorMetadata::new(
                                "activation",
                                RuntimeErrorDomain::Runtime,
                                "agent_reconciliation_pending",
                                true,
                                HttpErrorCommitState::DefinitelyNotCommitted,
                            )
                            .with_agent_id(agent_id)
                            .with_identity_incarnation(key.identity_incarnation),
                        );
                        response
                    }
                    MutationOwnerError::TicketMismatch => {
                        let response = http_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            HttpErrorEnvelope::new(
                                "runtime_invariant_violation",
                                "agent mutation publication ticket mismatch",
                            )
                            .domain(RuntimeErrorDomain::Runtime)
                            .retryable(false)
                            .context("stage", "activation")
                            .context("commit_state", "definitely_not_committed"),
                        );
                        holon_server::error::record_http_error_metadata(
                            HttpServerErrorMetadata::new(
                                "activation",
                                RuntimeErrorDomain::Runtime,
                                "runtime_invariant_violation",
                                false,
                                HttpErrorCommitState::DefinitelyNotCommitted,
                            )
                            .with_agent_id(agent_id),
                        );
                        response
                    }
                };
            }
            error_response_with_context(
                error,
                "activation",
                Some(HttpErrorCommitState::DefinitelyNotCommitted),
                Some(agent_id),
                None,
                None,
            )
        }
        other => agent_access_error(other),
    }
}

#[allow(clippy::too_many_arguments)]
fn control_prompt_delivery_error(
    runtime: &crate::runtime::RuntimeHandle,
    agent_id: &str,
    target_incarnation: u64,
    expected_incarnation: Option<u64>,
    client_request_id: Option<String>,
    delivery_id: &str,
    created_attachment_paths: &[std::path::PathBuf],
    error: anyhow::Error,
) -> Result<Json<EnqueueResponse>, (StatusCode, Json<Value>)> {
    use crate::runtime::{
        mutation_owner::MutationOwnerError, RuntimeMutationIdentityRetired,
        StateMutationCommitCertainty, StateMutationPostCommitError,
        StateMutationReconcileUnknownError,
    };
    use crate::runtime_db::{persistence_certainty, PersistenceCertainty};

    // 1. Typed post-commit failure carries authoritative commit facts and any
    // delivery receipt produced by THIS request's SQL commit.
    if let Some(post_commit) = error
        .chain()
        .find_map(|source| source.downcast_ref::<StateMutationPostCommitError>())
    {
        let same_incarnation = post_commit.scope.agent_id == agent_id
            && post_commit.scope.identity_incarnation == target_incarnation
            && expected_incarnation.is_none_or(|expected| expected == target_incarnation);
        let matching_receipt = post_commit.delivery_receipt.as_ref().filter(|receipt| {
            receipt.delivery_id == delivery_id && receipt.target_agent_id == agent_id
        });
        if post_commit.commit_certainty == StateMutationCommitCertainty::Committed
            && post_commit.recoverable_derived_publication
            && same_incarnation
        {
            if let Some(receipt) = matching_receipt {
                if receipt.outcome == crate::types::AgentMessageDeliveryOutcome::Accepted {
                    if let Some(message_id) = receipt.message_id.as_ref() {
                        // Durably accepted in SQL: protect attachments, wake
                        // reconciliation/scheduler, emit sanitized WARN, and
                        // return 200 with the original message_id.
                        runtime.wake_for_post_commit_reconciliation();
                        let failed_domains = post_commit
                            .failed_domains
                            .iter()
                            .map(|domain| domain.as_str())
                            .collect::<Vec<_>>()
                            .join(",");
                        tracing::warn!(
                            target: "holon::http",
                            agent_id = %agent_id,
                            identity_incarnation = target_incarnation,
                            message_id = %message_id,
                            delivery_id = %delivery_id,
                            stage = post_commit.phase.as_str(),
                            commit_state = "committed",
                            failed_domains = %failed_domains,
                            idempotent_replay = receipt.idempotent_replay,
                            "operator prompt durably accepted; derived publication deferred for reconciliation"
                        );
                        return Ok(Json(EnqueueResponse {
                            ok: true,
                            agent_id: agent_id.to_owned(),
                            message_id: message_id.clone(),
                            disposition: client_request_id.map(|_| {
                                if receipt.idempotent_replay {
                                    "duplicate".into()
                                } else {
                                    "accepted".into()
                                }
                            }),
                        }));
                    }
                } else {
                    runtime.wake_for_post_commit_reconciliation();
                    cleanup_unreferenced_control_prompt_attachments(
                        runtime,
                        Some(delivery_id),
                        created_attachment_paths,
                    );
                    return Err(control_prompt_rejection_response(
                        agent_id,
                        receipt.rejection_code,
                        Some(target_incarnation),
                        Some(delivery_id),
                    ));
                }
            }
        }
        // Known commit with invariant corruption, cross-scope error, or missing
        // authoritative receipt: never delete attachments, never pretend
        // uncommitted or successful, classify as non-retryable 500.
        let code = if post_commit.invariant_violated || post_commit.cross_scope_detected {
            "runtime_invariant_violation"
        } else {
            "runtime_post_commit_publication_failed"
        };
        let failed_domains = post_commit
            .failed_domains
            .iter()
            .map(|domain| domain.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let written_agent_id = post_commit.scope.agent_id.as_str();
        let written_incarnation = post_commit.scope.identity_incarnation;
        let mut envelope = HttpErrorEnvelope::new(
            code,
            if post_commit.invariant_violated || post_commit.cross_scope_detected {
                "runtime mutation committed but invariant verification failed"
            } else {
                "runtime mutation committed but derived publication failed"
            },
        )
        .domain(RuntimeErrorDomain::Runtime)
        .retryable(false)
        .context("stage", post_commit.phase.as_str())
        .context("commit_state", post_commit.commit_certainty.as_str())
        .context("agent_id", written_agent_id)
        .context("identity_incarnation", written_incarnation.to_string())
        .context("delivery_id", delivery_id)
        .hint("do not blindly retry; inspect durable receipt and reconcile derived state");
        if !failed_domains.is_empty() {
            envelope = envelope.context("failed_domains", failed_domains);
        }
        let committed_message_id = matching_receipt.and_then(|r| r.message_id.clone());
        if let Some(message_id) = committed_message_id.as_deref() {
            envelope = envelope.context("message_id", message_id);
        }
        let response = http_error(StatusCode::INTERNAL_SERVER_ERROR, envelope);
        let mut metadata = HttpServerErrorMetadata::new(
            post_commit.phase.as_str(),
            RuntimeErrorDomain::Runtime,
            code,
            false,
            match post_commit.commit_certainty {
                StateMutationCommitCertainty::Committed => HttpErrorCommitState::Committed,
                StateMutationCommitCertainty::DefinitelyNotCommitted => {
                    HttpErrorCommitState::DefinitelyNotCommitted
                }
                StateMutationCommitCertainty::Unknown => HttpErrorCommitState::Unknown,
            },
        )
        .with_agent_id(written_agent_id)
        .with_identity_incarnation(written_incarnation)
        .with_delivery_id(delivery_id);
        if let Some(message_id) = committed_message_id {
            metadata = metadata.with_message_id(message_id);
        }
        holon_server::error::record_http_error_metadata(metadata);
        return Err(response);
    }

    // 2. Indeterminate persistence outcome: commit state is unknown; protect
    // attachments and forbid blind retry.
    if persistence_certainty(&error) == Some(PersistenceCertainty::Indeterminate) {
        return Err(error_response_with_context(
            error,
            "commit",
            Some(HttpErrorCommitState::Unknown),
            Some(agent_id),
            Some(target_incarnation),
            Some(delivery_id),
        ));
    }

    // 3. Typed non-retryable identity & idempotency conflicts (proven uncommitted).
    if let Some(crate::types::AgentMessageDeliveryError::StaleIncarnation {
        expected_incarnation,
        actual_incarnation,
    }) = error
        .chain()
        .find_map(|source| source.downcast_ref::<crate::types::AgentMessageDeliveryError>())
    {
        cleanup_unreferenced_control_prompt_attachments(
            runtime,
            Some(delivery_id),
            created_attachment_paths,
        );
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "code": "agent_incarnation_mismatch",
                "domain": "conflict",
                "error": "target agent identity changed; reload the conversation",
                "expected_incarnation": expected_incarnation,
                "actual_incarnation": actual_incarnation,
                "retryable": false,
            })),
        ));
    }
    if let Some(retired) = error
        .chain()
        .find_map(|source| source.downcast_ref::<RuntimeMutationIdentityRetired>())
    {
        cleanup_unreferenced_control_prompt_attachments(
            runtime,
            Some(delivery_id),
            created_attachment_paths,
        );
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "code": "agent_incarnation_mismatch",
                "domain": "conflict",
                "error": "target agent identity changed; reload the conversation",
                "expected_incarnation": retired.expected_incarnation,
                "actual_incarnation": retired.actual_incarnation,
                "retryable": false,
            })),
        ));
    }
    if error
        .chain()
        .any(|source| source.is::<crate::types::AgentMessageDeliveryError>())
    {
        cleanup_unreferenced_control_prompt_attachments(
            runtime,
            Some(delivery_id),
            created_attachment_paths,
        );
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "code": "idempotency_conflict",
                "domain": "conflict",
                "error": "client_request_id was reused with different prompt content",
                "retryable": false,
            })),
        ));
    }

    // 4. Pre-commit unrecoverable unknown prior commit (blocks this request;
    // this request itself never entered SQL).
    if let Some(unknown) = error
        .chain()
        .find_map(|source| source.downcast_ref::<StateMutationReconcileUnknownError>())
    {
        cleanup_unreferenced_control_prompt_attachments(
            runtime,
            Some(delivery_id),
            created_attachment_paths,
        );
        let response = http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            HttpErrorEnvelope::new(
                "runtime_commit_outcome_unknown",
                "prior runtime mutation commit outcome is unknown",
            )
            .domain(RuntimeErrorDomain::Runtime)
            .retryable(false)
            .context("stage", "admission")
            .context("commit_state", "definitely_not_committed")
            .context("prior_commit_state", "unknown")
            .hint("reconcile durable state before retrying; do not blindly resubmit"),
        );
        holon_server::error::record_http_error_metadata(
            HttpServerErrorMetadata::new(
                "admission",
                RuntimeErrorDomain::Runtime,
                "runtime_commit_outcome_unknown",
                false,
                HttpErrorCommitState::DefinitelyNotCommitted,
            )
            .with_agent_id(agent_id)
            .with_identity_incarnation(unknown.key.identity_incarnation)
            .with_delivery_id(delivery_id),
        );
        return Err(response);
    }

    // 5. Typed pre-commit MutationOwnerError (transient Busy/Replaced -> 409
    // retryable; recoverable NeedsReconcile -> 503 retryable; TicketMismatch ->
    // 500 non-retryable invariant violation).
    if let Some(owner_error) = error
        .chain()
        .find_map(|source| source.downcast_ref::<MutationOwnerError>())
    {
        return match owner_error {
            MutationOwnerError::Busy => {
                cleanup_unreferenced_control_prompt_attachments(
                    runtime,
                    Some(delivery_id),
                    created_attachment_paths,
                );
                Err(http_error(
                    StatusCode::CONFLICT,
                    HttpErrorEnvelope::new(
                        "agent_mutation_busy",
                        "target agent mutation owner is temporarily busy",
                    )
                    .domain(RuntimeErrorDomain::Conflict)
                    .retryable(true)
                    .context("stage", "admission")
                    .context("commit_state", "definitely_not_committed")
                    .hint("retry the request"),
                ))
            }
            MutationOwnerError::Replaced => {
                cleanup_unreferenced_control_prompt_attachments(
                    runtime,
                    Some(delivery_id),
                    created_attachment_paths,
                );
                Err(http_error(
                    StatusCode::CONFLICT,
                    HttpErrorEnvelope::new(
                        "agent_mutation_owner_replaced",
                        "target agent mutation owner was replaced",
                    )
                    .domain(RuntimeErrorDomain::Conflict)
                    .retryable(true)
                    .context("stage", "admission")
                    .context("commit_state", "definitely_not_committed")
                    .hint("retry the request"),
                ))
            }
            MutationOwnerError::NeedsReconcile(key) => {
                cleanup_unreferenced_control_prompt_attachments(
                    runtime,
                    Some(delivery_id),
                    created_attachment_paths,
                );
                let response = http_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    HttpErrorEnvelope::new(
                        "agent_reconciliation_pending",
                        "target agent is awaiting reconciliation of a prior mutation",
                    )
                    .domain(RuntimeErrorDomain::Runtime)
                    .retryable(true)
                    .context("stage", "admission")
                    .context("commit_state", "definitely_not_committed")
                    .hint("retry after reconciliation completes"),
                );
                holon_server::error::record_http_error_metadata(
                    HttpServerErrorMetadata::new(
                        "admission",
                        RuntimeErrorDomain::Runtime,
                        "agent_reconciliation_pending",
                        true,
                        HttpErrorCommitState::DefinitelyNotCommitted,
                    )
                    .with_agent_id(agent_id)
                    .with_identity_incarnation(key.identity_incarnation)
                    .with_delivery_id(delivery_id),
                );
                Err(response)
            }
            MutationOwnerError::TicketMismatch => {
                // Invariant failure without proven non-commit: protect attachments.
                let response = http_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    HttpErrorEnvelope::new(
                        "runtime_invariant_violation",
                        "agent mutation publication ticket mismatch",
                    )
                    .domain(RuntimeErrorDomain::Runtime)
                    .retryable(false)
                    .context("stage", "admission")
                    .context("commit_state", "unknown"),
                );
                holon_server::error::record_http_error_metadata(
                    HttpServerErrorMetadata::new(
                        "admission",
                        RuntimeErrorDomain::Runtime,
                        "runtime_invariant_violation",
                        false,
                        HttpErrorCommitState::Unknown,
                    )
                    .with_agent_id(agent_id)
                    .with_identity_incarnation(target_incarnation)
                    .with_delivery_id(delivery_id),
                );
                Err(response)
            }
        };
    }

    // 6. All other errors: clean up newly created attachments ONLY when proven
    // DefinitelyNotCommitted; otherwise protect references.
    let commit_state =
        if persistence_certainty(&error) == Some(PersistenceCertainty::DefinitelyNotCommitted) {
            cleanup_unreferenced_control_prompt_attachments(
                runtime,
                Some(delivery_id),
                created_attachment_paths,
            );
            HttpErrorCommitState::DefinitelyNotCommitted
        } else {
            HttpErrorCommitState::Unknown
        };
    Err(error_response_with_context(
        error,
        "admission",
        Some(commit_state),
        Some(agent_id),
        Some(target_incarnation),
        Some(delivery_id),
    ))
}

fn control_prompt_rejection_response(
    agent_id: &str,
    rejection_code: Option<crate::types::AgentMessageDeliveryRejectionCode>,
    identity_incarnation: Option<u64>,
    delivery_id: Option<&str>,
) -> (StatusCode, Json<Value>) {
    use crate::types::AgentMessageDeliveryRejectionCode as Rejection;
    match rejection_code {
        Some(Rejection::AgentStopped) => {
            stopped_agent_conflict("target agent is stopped", agent_id)
        }
        Some(Rejection::AgentDeleting) => agent_access_error(PublicAgentError::Deleting {
            agent_id: agent_id.to_owned(),
        }),
        Some(Rejection::AgentDeleted) => agent_access_error(PublicAgentError::Deleted {
            agent_id: agent_id.to_owned(),
        }),
        Some(Rejection::TargetNotFound) => not_found("target agent was not found"),
        Some(Rejection::MessageNotAuthorized) => http_error(
            StatusCode::FORBIDDEN,
            HttpErrorEnvelope::new(
                "message_not_authorized",
                "operator input is denied by the target message policy",
            )
            .domain(RuntimeErrorDomain::Policy)
            .retryable(false),
        ),
        _ => error_response_with_context(
            anyhow!("operator prompt admission rejected"),
            "admission",
            Some(HttpErrorCommitState::DefinitelyNotCommitted),
            Some(agent_id),
            identity_incarnation,
            delivery_id,
        ),
    }
}

fn cleanup_unreferenced_control_prompt_attachments(
    runtime: &crate::runtime::RuntimeHandle,
    delivery_id: Option<&str>,
    created_paths: &[std::path::PathBuf],
) {
    if created_paths.is_empty() {
        return;
    }
    let mut referenced_files = std::collections::BTreeSet::new();
    if let Some(delivery_id) = delivery_id {
        match runtime
            .runtime_db()
            .agent_message_deliveries()
            .latest(delivery_id)
        {
            Ok(Some(existing))
                if existing.outcome == crate::types::AgentMessageDeliveryOutcome::Accepted =>
            {
                let Some(message_id) = existing.message_id.as_deref() else {
                    return;
                };
                let Ok(Some(message)) = runtime.storage().read_message_by_id(message_id) else {
                    // Fail closed when the accepted message's references cannot be verified.
                    return;
                };
                if let Some(attachments) = message
                    .metadata
                    .as_ref()
                    .and_then(|meta| meta.get("materialized_attachments"))
                    .and_then(Value::as_array)
                {
                    for item in attachments {
                        if let Some(relative) = item.get("relative_path").and_then(Value::as_str) {
                            if let Some(file_name) = std::path::Path::new(relative)
                                .file_name()
                                .and_then(|n| n.to_str())
                            {
                                referenced_files.insert(file_name.to_owned());
                            }
                        }
                    }
                }
                if let MessageBody::Text { text } = &message.body {
                    for path in created_paths {
                        if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                            if text.contains(file_name) {
                                referenced_files.insert(file_name.to_owned());
                            }
                        }
                    }
                }
            }
            Err(_) => {
                // Fail closed when reference status cannot be verified.
                return;
            }
            Ok(_) => {}
        }
    }
    for path in created_paths {
        let is_referenced = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| referenced_files.contains(name));
        if !is_referenced {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn validate_control_provenance_field(
    name: &str,
    value: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_empty() || value != value.trim() || value.chars().any(char::is_control) {
        return Err(bad_request(format!(
            "invocation_context.{name} must be a trimmed non-empty value without control characters"
        )));
    }
    Ok(())
}

/// Resolve effective authority and optional declared caller for agent-aware
/// control mutations. Declared caller metadata is audit/default provenance only,
/// never an isolation gate; malformed or conflicting caller declarations fail
/// closed with 400 and never fall back to operator authority.
fn resolve_control_agent_authority<'a>(
    headers: &'a HeaderMap,
    provided_authority: Option<AuthorityClass>,
    invocation_context: Option<&crate::types::AgentInvocationContext>,
) -> Result<(Option<&'a str>, AuthorityClass), (StatusCode, Json<Value>)> {
    let header_caller = declared_control_caller(headers)?;
    let Some(context) = invocation_context else {
        return Ok((
            header_caller,
            provided_authority.unwrap_or(AuthorityClass::OperatorInstruction),
        ));
    };
    validate_control_provenance_field("caller_agent_id", Some(context.caller_agent_id.as_str()))?;
    holon_domain::ids::validate_agent_id_format(&context.caller_agent_id)
        .map_err(|_| bad_request("invocation_context.caller_agent_id is not a valid agent id"))?;
    if let Some(header_caller) = header_caller {
        if header_caller != context.caller_agent_id {
            return Err(bad_request(format!(
                "{HOLON_CALLER_AGENT_ID_HEADER} conflicts with invocation_context.caller_agent_id"
            )));
        }
    }
    validate_control_provenance_field("source_task_id", context.source_task_id.as_deref())?;
    validate_control_provenance_field("source_turn_id", context.source_turn_id.as_deref())?;
    validate_control_provenance_field(
        "source_work_item_id",
        context.source_work_item_id.as_deref(),
    )?;
    validate_control_provenance_field(
        "source_activation_id",
        context.source_activation_id.as_deref(),
    )?;
    let inherited = context.inherited_authority_class.ok_or_else(|| {
        bad_request(
            "invocation_context.inherited_authority_class is required when invocation_context is present",
        )
    })?;
    if let Some(provided) = provided_authority {
        if provided != inherited {
            return Err(bad_request(
                "authority_class conflicts with declared invocation context",
            ));
        }
    }
    Ok((header_caller, inherited))
}

fn validate_optional_non_empty_control_field(
    field: &str,
    value: Option<String>,
) -> Result<Option<String>, (StatusCode, Json<Value>)> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(bad_request(format!("{field} must not be empty")));
    }
    Ok(Some(trimmed.to_string()))
}

fn reject_legacy_agent_invocation_value(value: &Value) -> Result<(), (StatusCode, Json<Value>)> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    let legacy_fields = ["preset", "profile_preset", "visibility", "ownership"];
    let found = legacy_fields
        .into_iter()
        .find(|field| object.contains_key(*field))
        .or_else(|| {
            object
                .get("target")
                .and_then(Value::as_object)
                .and_then(|target| {
                    legacy_fields
                        .into_iter()
                        .find(|field| target.contains_key(*field))
                })
        });
    let Some(field) = found else {
        return Ok(());
    };
    Err(http_error(
        StatusCode::BAD_REQUEST,
        HttpErrorEnvelope::new(
            "legacy_agent_invocation_input",
            format!("InvokeAgent no longer accepts the legacy `{field}` field"),
        )
        .hint(
            "select target.kind=existing_agent or target.kind=new_subagent without legacy identity presets",
        )
        .extension("field", field),
    ))
}

fn normalize_trimmed_optional(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

async fn resolve_control_invocation_driver(
    runtime: &crate::runtime::RuntimeHandle,
    template: Option<&str>,
    input: Option<ControlAgentExecutionDriverInput>,
    native_model: bool,
) -> Result<(Option<crate::types::AgentExecutionDriver>, Option<String>), (StatusCode, Json<Value>)>
{
    use crate::types::{AgentExecutionDriver, AgentExecutionDriverKind};

    let (driver, acp_model) = if let Some(input) = input {
        let kind = AgentExecutionDriverKind::from_id(&input.kind).ok_or_else(|| {
            bad_request("unsupported target.execution_driver.kind; expected native or acp")
        })?;
        if kind == AgentExecutionDriverKind::Native
            && (input.model.is_some() || input.harness_profile.is_some() || input.role.is_some())
        {
            return Err(bad_request(
                "target.execution_driver.model, harness_profile and role require kind=acp",
            ));
        }
        (
            Some(AgentExecutionDriver {
                kind,
                harness_profile: normalize_trimmed_optional(input.harness_profile),
                role: normalize_trimmed_optional(input.role),
            }),
            normalize_trimmed_optional(input.model),
        )
    } else if let Some(template) = template.filter(|_| native_model) {
        let resolved = runtime
            .template_execution_driver(template)
            .await
            .map_err(error_response)?
            .unwrap_or_default();
        (Some(resolved), None)
    } else {
        (None, None)
    };
    if native_model && driver.as_ref().is_some_and(|d| !d.is_native()) {
        return Err(bad_request(
            "ACP agents do not accept a native provider target.model",
        ));
    }
    Ok((driver, acp_model))
}

pub async fn control_send_agent_message(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ControlAgentSendMessageRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let (declared_caller, authority_class) = resolve_control_agent_authority(
        &headers,
        request.authority_class,
        request.invocation_context.as_ref(),
    )?;
    let target_agent_id = request.target_agent_id.trim().to_string();
    if target_agent_id.is_empty() {
        return Err(bad_request("target_agent_id must not be empty"));
    }
    if let Err(error) = holon_domain::ids::validate_agent_id_format(&target_agent_id) {
        return Err(bad_request(format!(
            "target_agent_id is not a valid agent id: {error}"
        )));
    }
    let message = request.message.trim().to_string();
    if message.is_empty() {
        return Err(bad_request("message must not be empty"));
    }
    let reply_context_id =
        validate_optional_non_empty_control_field("reply_context_id", request.reply_context_id)?;
    let correlation_id =
        validate_optional_non_empty_control_field("correlation_id", request.correlation_id)?;
    let idempotency_key =
        validate_optional_non_empty_control_field("idempotency_key", request.idempotency_key)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let admission_context = control_admission_context(&state);
    let client_idempotency_key = idempotency_key.unwrap_or_else(crate::ids::message_id);
    let receipt = runtime
        .agent_messaging_service()
        .send(
            crate::types::AgentMessageSendRequest {
                target_agent_id: target_agent_id.clone(),
                content: MessageBody::Text { text: message },
                client_idempotency_key,
                correlation_id,
                causation_id: None,
                requested_priority: Some(Priority::Normal),
                forward: request.forward,
                reply_context_id,
            },
            authority_class,
        )
        .await
        .map_err(|error| {
            if matches!(
                error.downcast_ref::<crate::types::AgentMessageDeliveryError>(),
                Some(crate::types::AgentMessageDeliveryError::IdempotencyConflict { .. })
            ) {
                (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "ok": false,
                        "code": "idempotency_conflict",
                        "error": "idempotency_key was reused with different message content",
                        "retryable": false,
                    })),
                )
            } else {
                error_response(error)
            }
        })?;
    if let Err(error) = runtime
        .append_audit_event(
            "control_agent_send_message",
            json!({
                "sender_agent_id": agent_id,
                "target_agent_id": target_agent_id,
                "delivery_id": receipt.delivery_id,
                "declared_caller": declared_caller,
                "invocation_context": request.invocation_context,
                "authority_class": authority_class,
                "admission_context": admission_context,
            }),
        )
        .await
    {
        tracing::warn!(
            agent_id,
            delivery_id = %receipt.delivery_id,
            error = %error,
            "agent message send succeeded but control_agent_send_message audit append failed"
        );
    }
    Ok(Json(receipt))
}

pub async fn control_invoke_agent(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(raw_body): ApiJson<Value>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    reject_legacy_agent_invocation_value(&raw_body)?;
    let request: ControlAgentInvokeRequest = serde_json::from_value(raw_body)
        .map_err(|error| bad_request(format!("invalid invoke request: {error}")))?;
    let (declared_caller, authority_class) = resolve_control_agent_authority(
        &headers,
        request.authority_class,
        request.invocation_context.as_ref(),
    )?;
    let initial_message = request.initial_message.trim().to_string();
    if initial_message.is_empty() {
        return Err(bad_request("initial_message must not be empty"));
    }
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let admission_context = control_admission_context(&state);
    let (target, execution_driver, acp_model) = match request.target {
        ControlAgentInvokeTarget::ExistingAgent {
            agent_id: target_agent_id,
            reply_timeout_ms,
        } => {
            let target_agent_id = target_agent_id.trim().to_string();
            if target_agent_id.is_empty() {
                return Err(bad_request("target.agent_id must not be empty"));
            }
            if let Err(error) = holon_domain::ids::validate_agent_id_format(&target_agent_id) {
                return Err(bad_request(format!(
                    "target.agent_id is not a valid agent id: {error}"
                )));
            }
            (
                crate::types::InvokeAgentTarget::ExistingAgent {
                    agent_id: target_agent_id,
                    reply_timeout_ms,
                },
                None,
                None,
            )
        }
        ControlAgentInvokeTarget::NewSubagent {
            template,
            name,
            workspace_mode,
            model,
            execution_driver,
        } => {
            let name = match name {
                Some(name) => Some(
                    crate::types::normalize_agent_name(&name)
                        .map_err(|error| bad_request(format!("target.name is invalid: {error}")))?,
                ),
                None => None,
            };
            let template = normalize_trimmed_optional(template);
            let (driver, acp_model) = resolve_control_invocation_driver(
                &runtime,
                template.as_deref(),
                execution_driver,
                model.is_some(),
            )
            .await?;
            let model_resolution = runtime
                .resolve_agent_model_request("InvokeAgent", model)
                .await
                .map_err(error_response)?;
            (
                crate::types::InvokeAgentTarget::NewSubagent {
                    template,
                    name,
                    workspace_mode,
                    model_resolution: Some(model_resolution),
                },
                driver,
                acp_model,
            )
        }
    };
    let receipt = runtime
        .agent_invocation_service()
        .invoke_with_execution_driver(
            crate::types::InvokeAgentRequest {
                target,
                message: initial_message,
                authority_class,
            },
            execution_driver,
            acp_model,
        )
        .await
        .map_err(error_response)?;
    if let Err(error) = runtime
        .append_audit_event(
            "control_agent_invoke",
            json!({
                "caller_agent_id": agent_id,
                "invoked_agent_id": receipt.agent_id,
                "created": receipt.created,
                "task_id": receipt.task_handle.task_id,
                "declared_caller": declared_caller,
                "invocation_context": request.invocation_context,
                "authority_class": authority_class,
                "admission_context": admission_context,
            }),
        )
        .await
    {
        tracing::warn!(
            agent_id,
            task_id = %receipt.task_handle.task_id,
            error = %error,
            "agent invocation succeeded but control_agent_invoke audit append failed"
        );
    }
    Ok(Json(receipt))
}

pub async fn control_enqueue_agent(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ControlAgentEnqueueRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let (declared_caller, authority_class) = resolve_control_agent_authority(
        &headers,
        request.authority_class,
        request.invocation_context.as_ref(),
    )?;
    let text = request.text.trim().to_string();
    if text.is_empty() {
        return Err(bad_request("text must not be empty"));
    }
    let priority = request.priority.unwrap_or(Priority::Next);
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let admission_context = control_admission_context(&state);
    let agent_state = runtime.agent_state().await.map_err(error_response)?;
    // Unlike the in-turn `Enqueue` tool, control-plane HTTP/CLI calls may arrive
    // while the target agent is idle between turns, so fall back to the active
    // focused `current_work_item_id` when no active execution binding or turn
    // work item is set.
    let work_item_id = agent_state
        .current_execution_binding
        .as_ref()
        .and_then(|binding| binding.work_item_id.clone())
        .or(agent_state.current_turn_work_item_id)
        .or(agent_state.current_work_item_id);
    let effective_authority = authority_class.for_self_enqueue();
    let mut message = crate::types::MessageEnvelope::new(
        agent_id.clone(),
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: TOOL_ENQUEUE_SUBSYSTEM.into(),
        },
        effective_authority,
        priority.clone(),
        MessageBody::Text { text: text.clone() },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        crate::types::AdmissionContext::RuntimeOwned,
    );
    message.work_item_id = work_item_id.clone();
    let enqueued = runtime.enqueue(message).await.map_err(error_response)?;
    if let Err(error) = runtime
        .append_audit_event(
            "control_agent_enqueue",
            json!({
                "target_agent_id": agent_id,
                "message_id": enqueued.id,
                "priority": priority,
                "work_item_id": work_item_id,
                "declared_caller": declared_caller,
                "invocation_context": request.invocation_context,
                "provided_authority": authority_class,
                "effective_authority": effective_authority,
                "admission_context": admission_context,
            }),
        )
        .await
    {
        tracing::warn!(
            agent_id,
            message_id = %enqueued.id,
            error = %error,
            "agent enqueue succeeded but control_agent_enqueue audit append failed"
        );
    }
    Ok(Json(crate::types::EnqueueResult {
        enqueued: true,
        priority,
        follow_up_text: text.clone(),
        summary_text: Some(format!("enqueued follow-up: {text}")),
    }))
}

#[derive(Debug)]
struct MaterializedControlPrompt {
    text: String,
    created_paths: Vec<std::path::PathBuf>,
    attachments: Vec<crate::runtime::MaterializedPromptAttachment>,
}

fn control_prompt_text_with_attachments(
    agent_home: &std::path::Path,
    request: ControlPromptRequest,
    max_attachment_bytes: u64,
) -> Result<MaterializedControlPrompt> {
    if request.attachments.is_empty() {
        return Ok(MaterializedControlPrompt {
            text: request.text,
            created_paths: Vec::new(),
            attachments: Vec::new(),
        });
    }

    let inbox = agent_home.join("media").join("inbox");
    std::fs::create_dir_all(&inbox)
        .with_context(|| format!("create media inbox at {}", inbox.display()))?;

    let stable_request_id = request.client_request_id.clone();
    let mut text = request.text;
    let mut created_paths = Vec::new();
    let mut attachments = Vec::new();
    let materialization = (|| -> Result<()> {
        for (index, attachment) in request.attachments.into_iter().enumerate() {
            let position = index + 1;
            match attachment {
                ControlPromptAttachment::Image(ControlPromptImageAttachment {
                    name,
                    media_type,
                    data_base64,
                }) => {
                    let bytes = decode_control_prompt_attachment(
                        "image",
                        position,
                        &data_base64,
                        max_attachment_bytes,
                    )?;
                    let extension = image_extension_for_media_type(&media_type)
                        .ok_or_else(|| anyhow!("unsupported image media type: {media_type}"))?;
                    let written = write_control_prompt_attachment(
                        &inbox,
                        "image",
                        position,
                        name.as_deref(),
                        extension,
                        bytes,
                        stable_request_id.as_deref(),
                    )?;
                    created_paths.extend(written.created_path);
                    let normalized_media_type = media_type
                        .split(';')
                        .next()
                        .unwrap_or(&media_type)
                        .trim()
                        .to_ascii_lowercase();
                    attachments.push(crate::runtime::MaterializedPromptAttachment {
                        kind: "image".into(),
                        relative_path: format!("media/inbox/{}", written.file_name),
                        media_type: (!normalized_media_type.is_empty())
                            .then_some(normalized_media_type),
                        name: name.clone(),
                    });
                    append_attachment_separator(&mut text);
                    text.push_str(&format!(
                        "\n![{}]({})",
                        markdown_alt_text(name.as_deref())
                            .unwrap_or_else(|| format!("image {}", position)),
                        markdown_absolute_path(&inbox.join(&written.file_name))
                    ));
                }
                ControlPromptAttachment::File(ControlPromptFileAttachment {
                    name,
                    media_type,
                    data_base64,
                }) => {
                    let bytes = decode_control_prompt_attachment(
                        "file",
                        position,
                        &data_base64,
                        max_attachment_bytes,
                    )?;
                    let extension = file_extension_for_attachment(name.as_deref(), &media_type);
                    let written = write_control_prompt_attachment(
                        &inbox,
                        "file",
                        position,
                        name.as_deref(),
                        &extension,
                        bytes,
                        stable_request_id.as_deref(),
                    )?;
                    created_paths.extend(written.created_path);
                    let normalized_media_type = media_type
                        .split(';')
                        .next()
                        .unwrap_or(&media_type)
                        .trim()
                        .to_ascii_lowercase();
                    attachments.push(crate::runtime::MaterializedPromptAttachment {
                        kind: "file".into(),
                        relative_path: format!("media/inbox/{}", written.file_name),
                        media_type: (!normalized_media_type.is_empty())
                            .then_some(normalized_media_type),
                        name: name.clone(),
                    });
                    append_attachment_separator(&mut text);
                    text.push_str(&format!(
                        "\n[{}]({})",
                        markdown_alt_text(name.as_deref())
                            .unwrap_or_else(|| format!("file {}", position)),
                        markdown_absolute_path(&inbox.join(&written.file_name))
                    ));
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = materialization {
        remove_materialized_control_prompt_attachments(&created_paths);
        return Err(error);
    }

    Ok(MaterializedControlPrompt {
        text,
        created_paths,
        attachments,
    })
}

fn decode_control_prompt_attachment(
    label: &str,
    position: usize,
    data_base64: &str,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let bytes = BASE64_STANDARD
        .decode(data_base64.as_bytes())
        .with_context(|| format!("decode {label} attachment {position}"))?;
    if bytes.is_empty() {
        return Err(anyhow!("{label} attachment {position} is empty"));
    }
    if bytes.len() as u64 > max_bytes {
        return Err(anyhow!(
            "{label} attachment {position} exceeds {max_bytes} bytes"
        ));
    }
    Ok(bytes)
}

struct WrittenControlPromptAttachment {
    file_name: String,
    created_path: Option<std::path::PathBuf>,
}

fn write_control_prompt_attachment(
    inbox: &std::path::Path,
    label: &str,
    position: usize,
    name: Option<&str>,
    extension: &str,
    bytes: Vec<u8>,
    stable_request_id: Option<&str>,
) -> Result<WrittenControlPromptAttachment> {
    use sha2::{Digest, Sha256};
    use std::io::Write as _;

    let stem = safe_media_stem(name).unwrap_or_else(|| label.to_string());
    let prefix = stable_request_id.map_or_else(
        || {
            format!(
                "{}-{}",
                Utc::now().format("%Y%m%dT%H%M%S%3fZ"),
                crate::ids::runtime_id("att")
            )
        },
        |request_id| {
            let mut digest = Sha256::new();
            digest.update(b"holon.control-prompt-attachment.v1\0");
            digest.update(request_id.as_bytes());
            digest.update(b"\0");
            digest.update(position.to_le_bytes());
            digest.update(b"\0");
            digest.update(&bytes);
            let digest = digest.finalize();
            let short = digest[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            format!("request-{short}")
        },
    );
    let file_name = format!("{}-{}-{}.{}", prefix, position, stem, extension);
    let path = inbox.join(&file_name);
    let created_path = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            if let Err(error) = file.write_all(&bytes) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(error)
                    .with_context(|| format!("write {label} attachment to {}", path.display()));
            }
            Some(path)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = std::fs::read(&path).with_context(|| {
                format!("read existing {label} attachment at {}", path.display())
            })?;
            if existing != bytes {
                return Err(anyhow!(
                    "refusing to replace existing {label} attachment at {}",
                    path.display()
                ));
            }
            None
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("create {label} attachment at {}", path.display()));
        }
    };
    Ok(WrittenControlPromptAttachment {
        file_name,
        created_path,
    })
}

fn remove_materialized_control_prompt_attachments(paths: &[std::path::PathBuf]) {
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

fn append_attachment_separator(text: &mut String) {
    if !text.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
}

fn image_extension_for_media_type(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn file_extension_for_attachment(name: Option<&str>, media_type: &str) -> String {
    safe_media_extension(name)
        .map(str::to_ascii_lowercase)
        .or_else(|| file_extension_for_media_type(media_type).map(str::to_string))
        .unwrap_or_else(|| "bin".to_string())
}

fn file_extension_for_media_type(media_type: &str) -> Option<&'static str> {
    match media_type.split(';').next().unwrap_or(media_type).trim() {
        "application/pdf" => Some("pdf"),
        "text/plain" => Some("txt"),
        "text/markdown" | "text/x-markdown" => Some("md"),
        "application/json" | "application/ld+json" => Some("json"),
        "text/csv" => Some("csv"),
        "text/html" => Some("html"),
        "application/javascript" | "text/javascript" => Some("js"),
        "application/typescript" | "text/typescript" => Some("ts"),
        "text/x-rust" => Some("rs"),
        "text/x-python" | "application/x-python-code" => Some("py"),
        "application/xml" | "text/xml" => Some("xml"),
        "application/zip" => Some("zip"),
        "application/gzip" => Some("gz"),
        _ => None,
    }
}

fn safe_media_stem(name: Option<&str>) -> Option<String> {
    let name = name?;
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    let safe = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(48)
        .collect::<String>();
    (!safe.is_empty()).then_some(safe)
}

fn safe_media_extension(name: Option<&str>) -> Option<&str> {
    let name = name?;
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (_, extension) = name.rsplit_once('.')?;
    let extension = extension.trim();
    if extension.is_empty() || extension.len() > 16 {
        return None;
    }
    extension
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric())
        .then_some(extension)
}

fn markdown_alt_text(name: Option<&str>) -> Option<String> {
    let alt = name?
        .chars()
        .filter(|ch| !matches!(ch, '[' | ']' | '(' | ')' | '\n' | '\r'))
        .collect::<String>();
    (!alt.trim().is_empty()).then(|| alt.trim().to_string())
}

/// Characters that would break a bare Markdown link destination or be
/// misinterpreted as URL delimiters by clients. Non-ASCII bytes stay
/// percent-encoded (they decode the same way).
static MARKDOWN_PATH_SEGMENT_ESCAPE: percent_encoding::AsciiSet = percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'(')
    .add(b')')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'|')
    .add(b'^');

fn percent_encode_path_segment(segment: &str) -> String {
    percent_encoding::utf8_percent_encode(segment, &MARKDOWN_PATH_SEGMENT_ESCAPE).to_string()
}

fn markdown_absolute_path(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .split('/')
        .map(percent_encode_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace_summary(
        trace_id: impl Into<String>,
        completed_at_seconds: i64,
    ) -> crate::observability::RecentTraceSummary {
        let completed_at =
            chrono::DateTime::from_timestamp(completed_at_seconds, 0).expect("valid timestamp");
        crate::observability::RecentTraceSummary {
            trace_id: trace_id.into(),
            started_at: completed_at,
            completed_at,
            duration_us: 0,
            span_count: 1,
            dropped_spans_by_name: std::collections::BTreeMap::new(),
            dropped_spans: 0,
            error_count: 0,
        }
    }

    #[test]
    fn trace_search_merge_deduplicates_sorts_and_applies_global_limit() {
        let recent = (0..75)
            .map(|index| trace_summary(format!("recent-{index}"), index + 200))
            .collect();
        let mut persisted = (100..200)
            .map(|index| trace_summary(format!("persisted-{index}"), index))
            .collect::<Vec<_>>();
        persisted.push(trace_summary("recent-50", 200));

        let merged = merge_trace_search_results(recent, persisted);

        assert_eq!(merged.len(), MAX_TRACE_SEARCH_RESULTS);
        assert_eq!(merged[0].trace_id, "recent-74");
        assert_eq!(merged.last().unwrap().trace_id, "persisted-175");
        assert_eq!(
            merged
                .iter()
                .filter(|trace| trace.trace_id == "recent-50")
                .count(),
            1
        );
    }

    #[test]
    fn quarantined_runtime_db_degrades_runtime_status() {
        use crate::runtime_db::RuntimeDbProtectionState;

        let response: RuntimeStatusResponse = serde_json::from_value(json!({
            "ok": true,
            "healthy": true,
            "pid": 42,
            "home_dir": "/tmp/holon",
            "socket_path": "/tmp/holon.sock",
            "http_addr": "127.0.0.1:7878",
            "started_at": "2026-09-13T00:00:00Z",
            "config_fingerprint": "test"
        }))
        .unwrap();
        let response = apply_runtime_db_protection(
            response,
            RuntimeDbProtectionStatus {
                state: RuntimeDbProtectionState::Quarantined,
                evidence: Some("deleted-open sidecar".into()),
            },
        );

        assert!(!response.healthy);
        assert_eq!(
            serde_json::to_value(response).unwrap()["runtime_db_protection"],
            json!({
                "state": "quarantined",
                "evidence": "deleted-open sidecar"
            })
        );
    }

    #[test]
    fn runtime_mutable_config_keys_include_reloadable_settings() {
        assert!(is_runtime_mutable_config_key("vision.default"));
        assert!(is_runtime_mutable_config_key("image_generation.default"));
        assert!(is_runtime_mutable_config_key("decision.enabled"));
        assert!(is_runtime_mutable_config_key("decision.model"));
        assert!(is_runtime_mutable_config_key("decision.local_onnx.preset"));
        assert!(is_runtime_mutable_config_key("api.csrf.trusted_origins"));
        assert!(is_runtime_mutable_config_key("local_apps.max_asset_bytes"));
        assert!(is_runtime_mutable_config_key("local_apps.csp"));
        assert!(is_runtime_mutable_config_key(
            "api.prompt.attachment_max_bytes"
        ));
        for key in [
            "runtime.daemon_disk_monitor_enabled",
            "runtime.daemon_disk_monitor_interval_secs",
            "runtime.daemon_disk_warn_free_bytes",
            "runtime.daemon_disk_warn_free_percent",
            "runtime.command_task_min_free_disk_bytes",
            "runtime.command_task_min_free_disk_percent",
        ] {
            assert!(is_runtime_mutable_config_key(key), "{key}");
        }
        assert!(!is_runtime_mutable_config_key("runtime.scheduler"));
    }

    #[test]
    fn control_prompt_request_ignores_unknown_fields() {
        let request: ControlPromptRequest = serde_json::from_value(json!({
            "text": "hello",
            "future_field": true
        }))
        .unwrap();

        assert_eq!(request.text, "hello");
        assert_eq!(request.work_item_id, None);
        assert!(request.attachments.is_empty());
    }

    fn encoded(bytes: &[u8]) -> String {
        BASE64_STANDARD.encode(bytes)
    }

    fn inbox_files(home: &std::path::Path) -> Vec<String> {
        let inbox = home.join("media").join("inbox");
        let mut files = std::fs::read_dir(inbox)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        files.sort();
        files
    }

    #[test]
    fn markdown_absolute_path_keeps_readable_characters_literal() {
        let path = std::path::Path::new(
            "/Users/jolestar/.holon/agents/subagent_53d58c44443eea8/media/inbox/20261213T170614639Z-1-Screenshot-2026-12-14-at-1-05-25.png",
        );
        let markdown = markdown_absolute_path(path);
        assert_eq!(markdown, path.to_string_lossy());
        assert!(!markdown.contains('%'), "unexpected encoding: {markdown}");
    }

    #[test]
    fn markdown_absolute_path_escapes_link_breaking_characters() {
        let path = std::path::Path::new("/tmp/a b#c?d%e(f)[g]<h>`i\\j\"k.png");
        let markdown = markdown_absolute_path(path);
        assert_eq!(
            markdown,
            "/tmp/a%20b%23c%3Fd%25e%28f%29%5Bg%5D%3Ch%3E%60i%5Cj%22k.png"
        );
        let decoded = percent_encoding::percent_decode_str(&markdown)
            .decode_utf8()
            .unwrap();
        assert_eq!(decoded.as_ref(), path.to_string_lossy().as_ref());
    }

    #[test]
    fn prompt_attachments_materialize_links_and_sanitize_file_names() {
        for (
            case,
            prompt_text,
            attachment,
            expected_suffix,
            expected_bytes,
            markdown_prefix,
            forbidden,
        ) in [
            (
                "image_markdown_preview",
                "look",
                ControlPromptAttachment::Image(ControlPromptImageAttachment {
                    name: Some("diagram.png".into()),
                    media_type: "image/png".into(),
                    data_base64: encoded(b"png"),
                }),
                "-diagram.png",
                b"png".as_slice(),
                Some("look\n\n![diagram.png]("),
                None,
            ),
            (
                "file_plain_absolute_link",
                "read this",
                ControlPromptAttachment::File(ControlPromptFileAttachment {
                    name: Some("report.pdf".into()),
                    media_type: "application/pdf".into(),
                    data_base64: encoded(b"%PDF-1.7"),
                }),
                "-report.pdf",
                b"%PDF-1.7",
                Some("read this\n\n[report.pdf]("),
                Some("![report.pdf]"),
            ),
            (
                "dangerous_name_stays_inside_inbox",
                "",
                ControlPromptAttachment::File(ControlPromptFileAttachment {
                    name: Some("../../secret[name].md".into()),
                    media_type: "text/markdown".into(),
                    data_base64: encoded(b"# secret"),
                }),
                "-secret-name.md",
                b"# secret",
                None,
                None,
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let text = control_prompt_text_with_attachments(
                home.path(),
                ControlPromptRequest {
                    text: prompt_text.into(),
                    expected_incarnation: None,
                    work_item_id: None,
                    attachments: vec![attachment],
                    client_request_id: None,
                },
                crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES,
            )
            .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"))
            .text;

            let files = inbox_files(home.path());
            assert_eq!(files.len(), 1, "case={case}");
            assert!(
                files[0].ends_with(expected_suffix),
                "case={case}: {}",
                files[0]
            );
            let absolute_path = home.path().join("media").join("inbox").join(&files[0]);
            assert_eq!(
                std::fs::read(&absolute_path).unwrap(),
                expected_bytes,
                "case={case}"
            );
            if let Some(prefix) = markdown_prefix {
                assert!(
                    text.contains(&format!(
                        "{prefix}{})",
                        markdown_absolute_path(&absolute_path)
                    )),
                    "case={case}: {text}"
                );
            }
            if let Some(disallowed) = forbidden {
                assert!(!text.contains(disallowed), "case={case}: {text}");
            }
            assert!(!home.path().join("secret[name].md").exists(), "case={case}");
        }
    }

    #[test]
    fn control_prompt_records_structured_materialized_attachments_in_message_metadata() {
        let home = tempfile::tempdir().unwrap();
        let png_bytes = b"\x89PNG\r\n\x1a\npayload";
        let materialized = control_prompt_text_with_attachments(
            home.path(),
            ControlPromptRequest {
                text: "look at this screenshot".into(),
                expected_incarnation: None,
                work_item_id: None,
                attachments: vec![
                    ControlPromptAttachment::Image(ControlPromptImageAttachment {
                        name: Some("screen.png".into()),
                        media_type: "image/png".into(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(png_bytes),
                    }),
                    ControlPromptAttachment::File(ControlPromptFileAttachment {
                        name: Some("notes.txt".into()),
                        media_type: "text/plain; charset=utf-8".into(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(b"hello"),
                    }),
                ],
                client_request_id: Some("req-att-1".into()),
            },
            crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES,
        )
        .unwrap();

        assert_eq!(materialized.attachments.len(), 2);
        assert_eq!(materialized.attachments[0].kind, "image");
        assert!(materialized.attachments[0]
            .relative_path
            .starts_with("media/inbox/"));
        assert!(materialized.attachments[0].relative_path.ends_with(".png"));
        assert_eq!(
            materialized.attachments[0].media_type.as_deref(),
            Some("image/png")
        );
        assert_eq!(
            materialized.attachments[0].name.as_deref(),
            Some("screen.png")
        );

        assert_eq!(materialized.attachments[1].kind, "file");
        assert!(materialized.attachments[1]
            .relative_path
            .starts_with("media/inbox/"));
        assert_eq!(
            materialized.attachments[1].media_type.as_deref(),
            Some("text/plain")
        );
        assert_eq!(
            materialized.attachments[1].name.as_deref(),
            Some("notes.txt")
        );

        let prepared =
            crate::runtime::AgentMessageDeliveryService::prepare_operator_control_prompt(
                crate::types::AgentMessageSendRequest {
                    target_agent_id: "acp-1".into(),
                    content: MessageBody::Text {
                        text: "look at this screenshot".into(),
                    },
                    client_idempotency_key: "req-att-1".into(),
                    correlation_id: None,
                    causation_id: None,
                    requested_priority: Some(Priority::Interject),
                    forward: false,
                    reply_context_id: None,
                },
                crate::types::AgentMessageCallerContext {
                    caller_principal: "operator".into(),
                    caller_agent_id: None,
                    principal_kind: crate::types::AgentMessagePrincipalKind::Operator,
                    route: "operator_control".into(),
                    origin: MessageOrigin::Operator {
                        actor_id: None,
                        actor_display_name: None,
                    },
                    authority_class: AuthorityClass::OperatorInstruction,
                    delivery_surface: MessageDeliverySurface::HttpControlPrompt,
                    admission_context: AdmissionContext::LocalProcess,
                    current_turn_id: None,
                    current_task_id: None,
                    current_work_item_id: None,
                    inherited_routing_context: None,
                    routing_activation_id: None,
                },
                None,
                materialized.text,
                None,
                Some("req-att-1".into()),
                23,
                materialized.attachments.clone(),
            )
            .unwrap();

        let meta = prepared
            .message()
            .metadata
            .as_ref()
            .expect("message metadata");
        let recorded = meta["materialized_attachments"]
            .as_array()
            .expect("materialized_attachments array");
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0]["kind"], "image");
        assert_eq!(
            recorded[0]["relative_path"],
            materialized.attachments[0].relative_path
        );
        assert_eq!(recorded[0]["media_type"], "image/png");
        assert_eq!(recorded[0]["name"], "screen.png");
    }

    #[test]
    fn file_attachment_infers_extension_from_media_type_or_uses_bin() {
        assert_eq!(
            file_extension_for_attachment(Some("README"), "text/markdown; charset=utf-8"),
            "md"
        );
        assert_eq!(
            file_extension_for_attachment(Some("blob"), "application/octet-stream"),
            "bin"
        );
        assert_eq!(
            file_extension_for_attachment(Some("../../src/main.rs"), "text/plain"),
            "rs"
        );
    }

    #[test]
    fn file_attachment_rejects_empty_content() {
        let home = tempfile::tempdir().unwrap();
        let error = control_prompt_text_with_attachments(
            home.path(),
            ControlPromptRequest {
                text: String::new(),
                expected_incarnation: None,
                work_item_id: None,
                attachments: vec![ControlPromptAttachment::File(ControlPromptFileAttachment {
                    name: Some("empty.txt".into()),
                    media_type: "text/plain".into(),
                    data_base64: encoded(b""),
                })],
                client_request_id: None,
            },
            crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES,
        )
        .unwrap_err();

        assert!(error.to_string().contains("file attachment 1 is empty"));
    }

    #[test]
    fn prompt_attachments_honor_configured_limit_and_cleanup_on_failure() {
        for kind in ["image", "file"] {
            let attachment = |bytes: &[u8]| {
                if kind == "image" {
                    ControlPromptAttachment::Image(ControlPromptImageAttachment {
                        name: Some("test.png".into()),
                        media_type: "image/png".into(),
                        data_base64: encoded(bytes),
                    })
                } else {
                    ControlPromptAttachment::File(ControlPromptFileAttachment {
                        name: Some("test.txt".into()),
                        media_type: "text/plain".into(),
                        data_base64: encoded(bytes),
                    })
                }
            };
            let request = |attachments| ControlPromptRequest {
                text: String::new(),
                expected_incarnation: None,
                work_item_id: None,
                attachments,
                client_request_id: None,
            };
            let home = tempfile::tempdir().unwrap();
            let accepted = control_prompt_text_with_attachments(
                home.path(),
                request(vec![attachment(b"abc")]),
                3,
            )
            .unwrap();
            assert_eq!(std::fs::read(&accepted.created_paths[0]).unwrap(), b"abc");
            remove_materialized_control_prompt_attachments(&accepted.created_paths);

            let error = control_prompt_text_with_attachments(
                home.path(),
                request(vec![attachment(b"abc"), attachment(b"abcd")]),
                3,
            )
            .unwrap_err();
            assert!(error
                .to_string()
                .contains(&format!("{kind} attachment 2 exceeds 3 bytes")));
            assert!(inbox_files(home.path()).is_empty());
        }
    }

    #[test]
    fn prompt_attachment_default_accepts_64_mib_and_rejects_one_byte_more() {
        let max_bytes = crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES;
        for size in [max_bytes, max_bytes + 1] {
            let data = encoded(&vec![b'x'; size as usize]);
            let result = decode_control_prompt_attachment("file", 1, &data, max_bytes);
            if size == max_bytes {
                assert_eq!(result.unwrap().len() as u64, max_bytes);
            } else {
                assert!(result.unwrap_err().to_string().contains("exceeds"));
            }
        }
    }
}

pub async fn create_operator_transport_binding(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<OperatorTransportBindingRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let target_agent_id = request.target_agent_id.unwrap_or_else(|| agent_id.clone());
    if target_agent_id != agent_id {
        return Err(bad_request(
            "operator transport binding target_agent_id must match route agent_id",
        ));
    }
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let delivery_auth = validate_operator_transport_delivery_auth(request.delivery_auth)?;
    let binding = OperatorTransportBinding {
        binding_id: non_empty_or_generated(request.binding_id, "opbind"),
        transport: require_non_empty(request.transport, "transport")?,
        operator_actor_id: require_non_empty(request.operator_actor_id, "operator_actor_id")?,
        target_agent_id,
        default_route_id: require_non_empty(request.default_route_id, "default_route_id")?,
        delivery_callback_url: require_non_empty(
            request.delivery_callback_url,
            "delivery_callback_url",
        )?,
        delivery_auth,
        capabilities: request.capabilities,
        provider: request.provider.and_then(non_empty_opt),
        provider_identity_ref: request.provider_identity_ref.and_then(non_empty_opt),
        status: OperatorTransportBindingStatus::Active,
        created_at: Utc::now(),
        last_seen_at: None,
        metadata: request.metadata,
    };
    let binding = runtime
        .upsert_operator_transport_binding(binding)
        .await
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "binding": binding,
    })))
}

pub async fn operator_ingress(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<OperatorIngressRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let text = require_non_empty(request.text, "text")?;
    let actor_id = require_non_empty(request.actor_id, "actor_id")?;
    let binding_id = require_non_empty(request.binding_id, "binding_id")?;
    let runtime = state
        .host
        .get_public_agent_for_external_ingress(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let Some(mut binding) = runtime
        .active_operator_transport_binding(&binding_id)
        .await
        .map_err(error_response)?
    else {
        return Err(forbidden("operator transport binding is not active"));
    };
    if binding.target_agent_id != agent_id {
        return Err(forbidden(
            "operator transport binding does not target this agent",
        ));
    }
    if binding.operator_actor_id != actor_id {
        return Err(forbidden("operator transport actor does not match binding"));
    }
    let expected_provider = binding
        .provider
        .as_deref()
        .unwrap_or(&binding.transport)
        .to_string();
    if let Some(provider) = request.provider.as_deref().and_then(non_empty_str) {
        if provider != expected_provider {
            return Err(forbidden(
                "operator transport provider does not match binding",
            ));
        }
    }

    binding.last_seen_at = Some(Utc::now());
    runtime
        .upsert_operator_transport_binding(binding.clone())
        .await
        .map_err(error_response)?;

    let reply_route_id = request.reply_route_id.and_then(non_empty_opt);
    let conversation_ref = request.conversation_ref.and_then(non_empty_opt);
    let interaction_id = crate::ids::interaction_id(&[
        &agent_id,
        "remote_operator_transport",
        &binding.binding_id,
        conversation_ref.as_deref().unwrap_or("default"),
    ]);
    let metadata = json!({
        "operator_transport": {
            "binding_id": binding.binding_id,
            "conversation_ref": conversation_ref,
            "transport": binding.transport,
            "reply_route_id": reply_route_id,
            "provider": request.provider.and_then(non_empty_opt).unwrap_or(expected_provider),
            "provider_identity_ref": binding.provider_identity_ref,
            "upstream_provider": request.upstream_provider,
            "provider_message_ref": request.provider_message_ref,
            "metadata": request.metadata,
        }
    });
    let message = InboundRequest {
        agent_id: agent_id.clone(),
        kind: MessageKind::OperatorPrompt,
        priority: Priority::Interject,
        origin: MessageOrigin::Operator {
            actor_id: Some(actor_id),
            actor_display_name: None,
        },
        authority_class: AuthorityClass::OperatorInstruction,
        body: MessageBody::Text { text },
        delivery_surface: MessageDeliverySurface::RemoteOperatorTransport,
        admission_context: AdmissionContext::OperatorTransportAuthenticated,
        work_item_id: None,
        metadata: Some(metadata),
        correlation_id: request.correlation_id,
        causation_id: request.causation_id,
        trace_context: None,
    }
    .into_message();
    let mut message = message;
    message
        .source_refs
        .insert("interaction_id".into(), interaction_id);
    let queued = runtime.enqueue(message).await.map_err(error_response)?;
    Ok(Json(EnqueueResponse {
        ok: true,
        agent_id,
        message_id: queued.id,
        disposition: None,
    }))
}

pub async fn control_debug_prompt(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<DebugPromptRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let admission_context = control_admission_context(&state);
    let effective_trust = request
        .authority_class
        .clone()
        .unwrap_or(AuthorityClass::OperatorInstruction);
    let boundary = state
        .host
        .public_agent_boundary_metadata(&agent_id)
        .map_err(agent_access_error)?;
    let prompt = state
        .host
        .preview_public_agent_prompt(
            &agent_id,
            request.text.clone(),
            effective_trust.clone(),
            request.budget,
        )
        .await
        .map_err(agent_access_error)?;
    let manifest_requested = request.manifest.unwrap_or(false);
    let manifest_json = if manifest_requested {
        Some(
            prompt
                .projection_manifest()
                .canonical_json()
                .map_err(|err| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": err.to_string()})),
                    )
                })?,
        )
    } else {
        None
    };
    let dump = if manifest_requested {
        None
    } else {
        Some(prompt.render_dump())
    };
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "admission_context": admission_context,
        "effective_trust": effective_trust,
        "boundary": boundary,
        "dump": dump,
        "manifest": manifest_json,
    })))
}

pub async fn control_wake(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ControlWakeRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    if request.reason.trim().is_empty() {
        return Err(forbidden("wake reason may not be empty"));
    }
    let admission_context = control_admission_context(&state);
    let runtime = state
        .host
        .get_public_agent_for_external_ingress(&agent_id)
        .await
        .map_err(|error| match error {
            PublicAgentError::Stopped { agent_id } => stopped_agent_conflict(
                format!(
                    "agent {} is stopped; wake does not override stopped; start first",
                    agent_id
                ),
                agent_id,
            ),
            other => agent_access_error(other),
        })?;
    let reason = request.reason.clone();
    let disposition = runtime
        .submit_wake_hint(WakeHint {
            agent_id: agent_id.clone(),
            reason: reason.clone(),
            description: None,
            source: request.source,
            scope: None,
            external_trigger_id: None,
            resource: None,
            body: None,
            content_type: None,
            correlation_id: request.correlation_id,
            causation_id: request.causation_id,
        })
        .await
        .map_err(error_response)?;
    runtime
        .append_audit_event(
            "wake_requested",
            json!({
                "target_agent_id": agent_id,
                "reason": reason,
                "admission_context": admission_context,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(WakeResponse {
        ok: true,
        agent_id,
        disposition,
    }))
}

#[cfg(test)]
mod external_trigger_tests {
    use super::*;
    use crate::types::{
        CallbackDeliveryMode, ExternalTriggerRecord, ExternalTriggerScope, ExternalTriggerStatus,
    };

    fn record(
        status: ExternalTriggerStatus,
        token: Option<&str>,
        token_hash: &str,
    ) -> ExternalTriggerRecord {
        ExternalTriggerRecord {
            external_trigger_id: "trigger-1".to_string(),
            target_agent_id: "agent-1".to_string(),
            scope: ExternalTriggerScope::Agent,
            delivery_mode: CallbackDeliveryMode::WakeHint,
            token: token.map(ToString::to_string),
            token_hash: token_hash.to_string(),
            status,
            created_at: chrono::Utc::now(),
            revoked_at: None,
            last_delivered_at: None,
            delivery_count: 0,
        }
    }

    #[test]
    fn reveal_decision_requires_active_token_and_matching_hash() {
        let hash = crate::callbacks::hash_callback_token("secret-token");

        let active = evaluate_external_trigger_reveal(&record(
            ExternalTriggerStatus::Active,
            Some("secret-token"),
            &hash,
        ));
        assert!(matches!(
            active,
            ExternalTriggerRevealDecision::Reveal { ref token } if token == "secret-token"
        ));

        let revoked = evaluate_external_trigger_reveal(&record(
            ExternalTriggerStatus::Revoked,
            Some("secret-token"),
            &hash,
        ));
        assert!(matches!(
            revoked,
            ExternalTriggerRevealDecision::TriggerNotActive
        ));

        let missing =
            evaluate_external_trigger_reveal(&record(ExternalTriggerStatus::Active, None, &hash));
        assert!(matches!(
            missing,
            ExternalTriggerRevealDecision::TokenUnavailable
        ));

        let empty = evaluate_external_trigger_reveal(&record(
            ExternalTriggerStatus::Active,
            Some(""),
            &hash,
        ));
        assert!(matches!(
            empty,
            ExternalTriggerRevealDecision::TokenUnavailable
        ));

        let mismatched = evaluate_external_trigger_reveal(&record(
            ExternalTriggerStatus::Active,
            Some("other-token"),
            &hash,
        ));
        assert!(matches!(
            mismatched,
            ExternalTriggerRevealDecision::TokenUnavailable
        ));
    }

    #[test]
    fn external_trigger_cursor_round_trips_and_rejects_malformed_input() {
        let encoded = encode_external_trigger_cursor("2026-11-19T04:00:00.000Z", "trigger-1");
        let decoded = decode_external_trigger_cursor(&encoded).expect("cursor decodes");
        assert_eq!(decoded.0, "2026-11-19T04:00:00.000Z");
        assert_eq!(decoded.1, "trigger-1");

        assert!(decode_external_trigger_cursor("not-base64!!").is_none());
        assert!(decode_external_trigger_cursor("aGk").is_none());
        let empty_pair = encode_external_trigger_cursor("", "");
        assert!(decode_external_trigger_cursor(&empty_pair).is_none());
    }

    #[test]
    fn external_trigger_fingerprint_takes_sixteen_lowercase_hex_chars() {
        assert_eq!(
            external_trigger_fingerprint(&"a".repeat(64)),
            "a".repeat(16)
        );
        assert_eq!(external_trigger_fingerprint("short"), "short");
    }

    /// `/health` is the unauthenticated listen-first probe (#4713): while
    /// startup recovery is in flight it answers 200 with a structured
    /// starting phase instead of refusing connections, and the phase names
    /// are fixed contract asserted here.
    #[tokio::test]
    async fn health_route_reports_starting_phase_then_ready_without_token() {
        use crate::daemon::RuntimeStartupPhase;
        use axum::{
            body::{to_bytes, Body},
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;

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
        let host = RuntimeHost::new_with_provider(
            config.clone(),
            Arc::new(crate::provider::StubProvider::new("unused")),
        )
        .unwrap();
        // `RuntimeServiceHandle` needs a DaemonConfig; AppConfig implements it.
        let runtime_service = crate::daemon::RuntimeServiceHandle::new_starting(&config).unwrap();
        let state = crate::http::AppState::for_tcp_with_runtime_service(
            host.clone(),
            Some(runtime_service.clone()),
        );

        let send = |state: crate::http::AppState| async move {
            let response = crate::http::router(state)
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri("/health")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            (status, value)
        };

        // Starting window: unauthenticated, HTTP 200, structured phase.
        let (status, body) = send(state).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["healthy"], false);
        assert_eq!(body["startup"]["phase"], "starting");
        assert!(body["startup"]["phase_elapsed_ms"].is_u64());
        assert!(body["startup"]["elapsed_ms"].is_u64());
        assert_eq!(body["startup"]["progress"]["pending"], 0);

        // Reconciling phase is published under its fixed name.
        runtime_service.set_startup_phase(RuntimeStartupPhase::PreparingDefaultAgent);
        let (status, body) = send(crate::http::AppState::for_tcp_with_runtime_service(
            host.clone(),
            Some(runtime_service.clone()),
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["startup"]["phase"], "preparing_default_agent");

        // Ready is terminal and healthy flips on the same handle.
        runtime_service.mark_healthy();
        let (status, body) = send(crate::http::AppState::for_tcp_with_runtime_service(
            host.clone(),
            Some(runtime_service.clone()),
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["healthy"], true);
        assert_eq!(body["startup"]["phase"], "ready");

        host.shutdown().await.unwrap();
    }
}
