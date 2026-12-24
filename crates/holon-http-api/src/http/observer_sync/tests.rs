use super::*;
use serde_json::Value;

const FIXTURE_DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/observer_sync"
);

fn load_fixture(name: &str) -> Value {
    let path = format!("{FIXTURE_DIR}/{name}");
    let raw =
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("failed to read {path}: {err}"));
    serde_json::from_str(&raw).unwrap_or_else(|err| panic!("invalid fixture {path}: {err}"))
}

#[test]
fn visibility_scope_for_isolated_principals() {
    let user_a = observer_visibility_scope_for("runtime_fixture", "user-a", "control", 0);
    let user_b = observer_visibility_scope_for("runtime_fixture", "user-b", "control", 0);

    assert_ne!(user_a, user_b);
    assert_eq!(
        user_a,
        observer_visibility_scope_for("runtime_fixture", "user-a", "control", 0)
    );
}

fn assert_round_trip<T: serde::de::DeserializeOwned + Serialize>(name: &str) -> T {
    let fixture = load_fixture(name);
    let parsed: T = serde_json::from_value(fixture.clone())
        .unwrap_or_else(|err| panic!("fixture {name} failed to deserialize: {err}"));
    let serialized = serde_json::to_value(&parsed)
        .unwrap_or_else(|err| panic!("fixture {name} failed to serialize: {err}"));
    assert_eq!(serialized, fixture, "fixture {name} does not round-trip");
    parsed
}

#[test]
fn evaluator_advertises_capabilities_by_verification_state() {
    let base = [
        CONVERSATION_READ_CAPABILITY,
        CONVERSATION_INCARNATION_CAPABILITY,
        CONVERSATION_LOCATE_CAPABILITY,
        CONVERSATION_HISTORY_BIDIRECTIONAL_CAPABILITY,
    ];
    for (case, verification, expected_prefix) in [
        (
            "default_only_conversation",
            ObserverSyncCapabilityVerification::default(),
            // The projection-effect contract is guaranteed per delivered
            // event by construction (#5808), so it is advertised regardless
            // of the legacy whole-inventory proof state.
            vec![PROJECTION_EFFECT_CAPABILITY],
        ),
        (
            "missing_identity_prerequisites_blocks_snapshots",
            ObserverSyncCapabilityVerification {
                roster_snapshot_verified: true,
                projection_snapshot_verified: true,
                brief_atomic_linkage_verified: true,
                event_projection_effect_complete: true,
                conversation_read_verified: true,
                ..Default::default()
            },
            vec![
                PROJECTION_EFFECT_CAPABILITY,
                ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY,
            ],
        ),
        (
            "roster_snapshot_independent",
            ObserverSyncCapabilityVerification {
                runtime_identity_stable: true,
                agent_identity_reserved: true,
                roster_snapshot_verified: true,
                ..Default::default()
            },
            vec![ROSTER_SNAPSHOT_CAPABILITY, PROJECTION_EFFECT_CAPABILITY],
        ),
        (
            "projection_snapshot_independent",
            ObserverSyncCapabilityVerification {
                runtime_identity_stable: true,
                agent_identity_reserved: true,
                projection_snapshot_verified: true,
                ..Default::default()
            },
            vec![PROJECTION_SNAPSHOT_CAPABILITY, PROJECTION_EFFECT_CAPABILITY],
        ),
        (
            "all_verified_without_conversation_diagnostic",
            ObserverSyncCapabilityVerification {
                runtime_identity_stable: true,
                agent_identity_reserved: true,
                roster_snapshot_verified: true,
                projection_snapshot_verified: true,
                event_projection_effect_complete: true,
                brief_atomic_linkage_verified: true,
                conversation_read_verified: false,
            },
            vec![
                ROSTER_SNAPSHOT_CAPABILITY,
                PROJECTION_SNAPSHOT_CAPABILITY,
                PROJECTION_EFFECT_CAPABILITY,
                ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY,
            ],
        ),
        (
            "all_verified_with_conversation_diagnostic",
            ObserverSyncCapabilityVerification {
                runtime_identity_stable: true,
                agent_identity_reserved: true,
                roster_snapshot_verified: true,
                projection_snapshot_verified: true,
                event_projection_effect_complete: true,
                brief_atomic_linkage_verified: true,
                conversation_read_verified: true,
            },
            vec![
                ROSTER_SNAPSHOT_CAPABILITY,
                PROJECTION_SNAPSHOT_CAPABILITY,
                PROJECTION_EFFECT_CAPABILITY,
                ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY,
            ],
        ),
    ] {
        let mut expected = expected_prefix;
        expected.extend(base);
        assert_eq!(
            advertised_observer_sync_capabilities(&verification),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn observer_sync_fixtures_round_trip() {
    let roster: AgentRosterSnapshot = assert_round_trip("agent_roster_snapshot.json");
    assert_eq!(
        roster.contract_version,
        AGENT_ROSTER_SNAPSHOT_CONTRACT_VERSION
    );
    for entry in &roster.agents {
        assert_brief_preview_bounded(entry.latest_brief.as_ref());
    }

    let projection: AgentProjectionSnapshot = assert_round_trip("agent_projection_snapshot.json");
    assert_eq!(
        projection.contract_version,
        AGENT_PROJECTION_SNAPSHOT_CONTRACT_VERSION
    );
    assert_brief_preview_bounded(projection.projection.latest_brief.as_ref());

    let error: RichCursorNotFoundError = assert_round_trip("cursor_not_found_error.json");
    assert!(!error.ok);
    assert_eq!(error.code, "cursor_not_found");
}

#[test]
fn projection_effect_serializes_rfc_values() {
    assert_eq!(
        serde_json::to_value(ProjectionEffect::None).unwrap(),
        Value::String("none".into())
    );
    assert_eq!(
        serde_json::to_value(ProjectionEffect::DisplayInvalidation).unwrap(),
        Value::String("display_invalidation".into())
    );
    assert_eq!(
        serde_json::from_value::<ProjectionEffect>(Value::String("none".into())).unwrap(),
        ProjectionEffect::None
    );
    assert_eq!(
        serde_json::from_value::<ProjectionEffect>(Value::String("display_invalidation".into()))
            .unwrap(),
        ProjectionEffect::DisplayInvalidation
    );
}

fn assert_brief_preview_bounded(latest_brief: Option<&AgentLatestBrief>) {
    let Some(brief) = latest_brief else {
        return;
    };
    assert!(
        brief.preview.len() <= LATEST_BRIEF_PREVIEW_MAX_UTF8_BYTES,
        "preview exceeds {} UTF-8 bytes",
        LATEST_BRIEF_PREVIEW_MAX_UTF8_BYTES
    );
}

mod roster_http_tests {
    use super::super::*;
    use crate::{
        config::AppConfig,
        host::RuntimeHost,
        provider::StubProvider,
        types::{
            AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        },
    };
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn roster_test_host() -> (tempfile::TempDir, RuntimeHost) {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )
        .unwrap();
        let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        let host =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
        host.ensure_default_agent_identity().unwrap();
        host.create_named_agent("web", None).await.unwrap();
        (home, host)
    }

    async fn authenticated_json(
        app: axum::Router,
        credential: &str,
        path: &str,
    ) -> serde_json::Value {
        let response = app
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", format!("Bearer {credential}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    #[tokio::test]
    async fn oidc_login_scope_matches_read_states_and_isolates_snapshot_cache() {
        let (home, _) = roster_test_host().await;
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        config.auth.mode = crate::authentication::AuthenticationMode::Oidc;
        let host =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
        let now = chrono::Utc::now();
        for (user_id, credential) in [
            ("user-a", "session-a"),
            ("user-b", "session-b"),
            ("user-a", "rotated-session-a"),
        ] {
            let authentication = host.runtime_db().authentication();
            authentication
                .upsert_user(&crate::authentication::AuthUserRecord {
                    user_id: user_id.to_string(),
                    issuer: "https://issuer.example".to_string(),
                    subject: user_id.to_string(),
                    display_name: None,
                    email: None,
                    created_at: now,
                    updated_at: now,
                    disabled_at: None,
                })
                .unwrap();
            authentication
                .create_session(&crate::authentication::AuthSessionRecord {
                    session_digest: crate::authentication::digest_secret(credential),
                    user_id: user_id.to_string(),
                    auth_method: "oidc".to_string(),
                    created_at: now,
                    expires_at: None,
                    last_seen_at: now,
                    revoked_at: None,
                })
                .unwrap();
        }
        let mut state = AppState::for_tcp(host);
        // Force cache hits throughout the test, including between users.
        state.projection_gate = Arc::new(crate::http::projection_gate::ProjectionGate::new(
            4,
            Duration::from_secs(60),
        ));
        let app = crate::http::router(state);
        let mut scopes = Vec::new();
        for credential in ["session-a", "session-b", "rotated-session-a"] {
            let roster = authenticated_json(app.clone(), credential, "/api/agents/snapshot").await;
            let projection = authenticated_json(
                app.clone(),
                credential,
                "/api/agents/web/projection-snapshot",
            )
            .await;
            let reads =
                authenticated_json(app.clone(), credential, "/api/agents/brief-read-states").await;
            let read = reads
                .as_array()
                .unwrap()
                .iter()
                .find(|read| read["agent_id"] == "web")
                .unwrap();
            let scope = roster["visibility_scope_id"].as_str().unwrap().to_string();
            assert_eq!(scope, projection["visibility_scope_id"]);
            assert_eq!(scope, read["visibility_scope_id"]);
            assert_eq!(roster["runtime_id"], projection["runtime_id"]);
            scopes.push(scope);
        }
        assert_ne!(scopes[0], scopes[1], "users must have isolated scopes");
        assert_eq!(scopes[0], scopes[2], "credential rotation preserves scope");
    }

    async fn get_snapshot(state: AppState) -> (StatusCode, serde_json::Value) {
        get_roster_route(state, "/api/agents/snapshot").await
    }

    async fn get_roster_route(state: AppState, uri: &str) -> (StatusCode, serde_json::Value) {
        let app = crate::http::router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn subagents_enforces_auth_and_validates_the_query_without_waking() {
        let (home, seeded_host) = roster_test_host().await;
        seeded_host.shutdown().await.unwrap();
        drop(seeded_host);
        // Agent creation loads the runtime; reopen its durable identity cold.
        let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        let host =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
        assert!(!host.has_runtime_entry_for_fixture("web").await);
        let route = "/api/agents/web/subagents";
        let mut private = AppState::for_tcp(host.clone());
        private.require_control_token = true;
        let (status, _) = get_roster_route(private, route).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        for suffix in ["?limit=0", "?limit=101", "?filter=other", "?cursor=invalid"] {
            let (status, body) =
                get_roster_route(AppState::for_tcp(host.clone()), &format!("{route}{suffix}"))
                    .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["code"], "invalid_argument");
        }
        assert!(!host.has_runtime_entry_for_fixture("web").await);
        let (status, body) = get_roster_route(AppState::for_tcp(host.clone()), route).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["subagents"], serde_json::json!([]));
        assert!(body["next_cursor"].is_null());
        assert!(!host.has_runtime_entry_for_fixture("web").await);
    }

    #[tokio::test]
    async fn roster_snapshot_serves_membership_anchors_and_bounded_preview() {
        let (_home, host) = roster_test_host().await;
        host.runtime_db()
            .audit_events()
            .append(
                Some("web"),
                &crate::types::AuditEvent::legacy(
                    "roster_http_event",
                    serde_json::json!({ "index": 1 }),
                ),
            )
            .unwrap();
        let long_preview = "预".repeat(400);
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO briefs (
                        evidence_id, agent_id, created_at, kind, preview, payload_json
                     ) VALUES ('brief-http', 'web', '2026-02-01T00:00:00.000Z', 'result', ?1, ?2)",
                rusqlite::params![
                    long_preview,
                    serde_json::json!({
                        "id": "brief-http",
                        "agent_id": "web",
                        "kind": "result",
                        "created_at": "2026-02-01T00:00:00.000Z",
                        "text": "brief text",
                    })
                    .to_string()
                ],
            )
            .unwrap();

        let (status, body) = get_snapshot(AppState::for_tcp(host)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["contract_version"], 1);
        assert!(!body["runtime_id"].as_str().unwrap().is_empty());
        assert!(!body["event_log_epoch"].as_str().unwrap().is_empty());
        assert!(body["visibility_scope_id"]
            .as_str()
            .is_some_and(|scope| scope.starts_with("vscope1_")));
        let agents = body["agents"].as_array().unwrap();
        let entry = agents
            .iter()
            .find(|entry| entry["agent"]["identity"]["agent_id"] == "web")
            .expect("web membership");
        assert!(entry["event_window"]["event_head_seq"].as_u64().unwrap() >= 1);
        assert!(entry["event_window"]["oldest_retained_seq"].is_u64());
        let brief = entry["latest_brief"].as_object().expect("latest brief");
        assert_eq!(brief["brief_id"], "brief-http");
        assert!(brief["created_event_seq"].is_null());
        let preview = brief["preview"].as_str().unwrap();
        assert!(
            preview.len() <= LATEST_BRIEF_PREVIEW_MAX_UTF8_BYTES,
            "preview was not bounded to {} UTF-8 bytes",
            LATEST_BRIEF_PREVIEW_MAX_UTF8_BYTES
        );
    }

    #[tokio::test]
    async fn roster_snapshot_authorizes_before_serving() {
        let (_home, host) = roster_test_host().await;
        let mut state = AppState::for_tcp(host);
        state.require_control_token = true;
        let (status, body) = get_snapshot(state).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "auth_required");
        assert!(body.get("agents").is_none());
    }

    #[tokio::test]
    async fn roster_snapshot_gates_on_durable_capability_verification() {
        let (_home, host) = roster_test_host().await;
        let mut state = AppState::for_tcp(host.clone());
        state.projection_gate =
            Arc::new(crate::http::ProjectionGate::new(1, Duration::from_secs(60)));
        let (status, _body) = get_snapshot(state.clone()).await;
        assert_eq!(status, StatusCode::OK);
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE observer_sync_capability_verifications
                     SET verified = 0 WHERE capability = 'roster_snapshot_verified'",
                [],
            )
            .unwrap();
        // The same gate still has warm bytes; capability revocation must win.
        let (status, body) = get_snapshot(state).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["code"], "capability_unavailable");
        assert!(body.get("agents").is_none());
    }

    #[tokio::test]
    async fn concurrent_snapshots_share_one_gate_and_queue_admission() {
        let (_home, host) = roster_test_host().await;
        let mut state = AppState::for_tcp(host.clone());
        // Two permits allow the two distinct snapshot keys to warm/build
        // concurrently without cross-key 429 rejections while 4 callers
        // per key still share a single leader and queue admission.
        state.projection_gate =
            Arc::new(crate::http::ProjectionGate::new(2, Duration::from_secs(60)));
        let app = crate::http::router(state.clone());
        let send = |uri: &'static str| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .method("GET")
                            .uri(uri)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                let value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                (status, value)
            }
        };
        // Warm both routes so the burst also covers cache-hit preflights.
        let (status, _) = send("/api/agents/snapshot").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send("/api/agents/web/projection-snapshot").await;
        assert_eq!(status, StatusCode::OK);

        // Short controlled overlap on one shared Router, AppState and
        // gate: within the queue bound and the route budget every caller
        // must succeed.
        let mut set = tokio::task::JoinSet::new();
        for uri in [
            "/api/agents/snapshot",
            "/api/agents/snapshot",
            "/api/agents/snapshot",
            "/api/agents/snapshot",
            "/api/agents/web/projection-snapshot",
            "/api/agents/web/projection-snapshot",
            "/api/agents/web/projection-snapshot",
            "/api/agents/web/projection-snapshot",
        ] {
            set.spawn(send(uri));
        }
        let mut served = 0usize;
        while let Some(joined) = set.join_next().await {
            let (status, body) = joined.expect("request task must finish");
            assert_eq!(status, StatusCode::OK, "snapshot burst body: {body}");
            served += 1;
        }
        assert_eq!(served, 8);
        // No queue-full rejection occurred: a rejection would have been a
        // 503 with projection_preflight_saturated, failing the asserts.
        state.projection_gate.close_and_drain().await;
    }

    #[tokio::test]
    async fn roster_snapshot_size_and_count_limits_are_all_or_nothing() {
        let (_home, host) = roster_test_host().await;
        for (case, max_agents, max_serialized_bytes) in [
            ("agent_count_limit", Some(0), None),
            ("serialized_size_limit", None, Some(16)),
        ] {
            let mut state = AppState::for_tcp(host.clone());
            if let Some(limit) = max_agents {
                state.roster_snapshot_limits.max_agents = limit;
            }
            if let Some(limit) = max_serialized_bytes {
                state.roster_snapshot_limits.max_serialized_bytes = limit;
            }
            let (status, body) = get_snapshot(state).await;
            assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "case={case}");
            assert_eq!(body["code"], "roster_snapshot_too_large", "case={case}");
            if let Some(limit) = max_agents {
                assert_eq!(body["max_agents"], limit, "case={case}");
            }
            assert!(body.get("agents").is_none(), "case={case}");
        }
    }

    #[tokio::test]
    async fn roster_snapshot_assembly_failure_fails_whole_response() {
        let (_home, host) = roster_test_host().await;
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE agent_states SET payload_json = '{not json' WHERE agent_id = 'web'",
                [],
            )
            .unwrap();
        let (status, body) = get_snapshot(AppState::for_tcp(host)).await;
        assert!(status.is_server_error(), "unexpected status {status}");
        assert_eq!(body["ok"], false);
        // All-or-nothing: no partial membership is ever serialized.
        assert!(body.get("agents").is_none());
    }

    #[tokio::test]
    async fn roster_snapshot_excludes_private_children_without_leaking_them() {
        let (_home, host) = roster_test_host().await;
        let mut private = AgentIdentityRecord::new(
            "child-secret",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some("web".into()),
            None,
        );
        private.status = crate::types::AgentRegistryStatus::Active;
        host.runtime_db()
            .agent_identities()
            .upsert(&private)
            .unwrap();
        host.runtime_db()
            .audit_events()
            .append(
                Some("child-secret"),
                &crate::types::AuditEvent::legacy(
                    "private_child_event",
                    serde_json::json!({ "secret": true }),
                ),
            )
            .unwrap();

        let (status, body) = get_snapshot(AppState::for_tcp(host)).await;
        assert_eq!(status, StatusCode::OK);
        let serialized = body.to_string();
        assert!(
            !serialized.contains("child-secret"),
            "private child leaked into the roster: {serialized}"
        );
        let agents = body["agents"].as_array().unwrap();
        // The runtime's default agent plus "web" are public members.
        assert_eq!(agents.len(), 2);
        let ids: Vec<&str> = agents
            .iter()
            .filter_map(|entry| entry["agent"]["identity"]["agent_id"].as_str())
            .collect();
        assert!(ids.contains(&"web"));
        assert!(!ids.contains(&"child-secret"));
    }
}

mod projection_http_tests {
    use super::super::*;
    use crate::{
        config::AppConfig,
        host::RuntimeHost,
        provider::StubProvider,
        types::{
            AgentDetail, AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset,
            AgentVisibility,
        },
    };
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn projection_test_host() -> (tempfile::TempDir, RuntimeHost) {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )
        .unwrap();
        let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        let host =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
        host.create_named_agent("web", None).await.unwrap();
        (home, host)
    }

    #[tokio::test]
    async fn lineage_children_snapshot_survives_host_clone_and_detail_http() -> anyhow::Result<()> {
        let (_home, host) = projection_test_host().await;
        let empty = host.operator_agent_detail("web").unwrap();
        let empty_wire = serde_json::to_value(&empty)?;
        assert!(empty_wire.get("lineage_children").is_none());
        assert_eq!(serde_json::from_value::<AgentDetail>(empty_wire)?, empty);
        let child = AgentIdentityRecord::new(
            "lineage-detail-child",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            Some("web".into()),
            None,
        );
        host.runtime_db().agent_identities().upsert(&child)?;
        let baseline = host.operator_agent_detail("web").unwrap();
        assert_eq!(baseline.lineage_children.len(), 1);
        let cloned = baseline.clone();
        assert_eq!(cloned, baseline);
        let response = axum::response::IntoResponse::into_response(axum::Json(cloned));
        let body = to_bytes(response.into_body(), usize::MAX).await?;
        let decoded: AgentDetail = serde_json::from_slice(&body)?;
        assert_eq!(decoded, baseline);
        let value: serde_json::Value = serde_json::from_slice(&body)?;
        assert!(value["lineage_children"].is_array());
        assert!(!String::from_utf8(body.to_vec())?.contains("_material"));

        let app = crate::http::router(AppState::for_tcp(host));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/control/agents/web/detail")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await?;
        assert_eq!(serde_json::from_slice::<AgentDetail>(&body)?, baseline);
        Ok(())
    }

    async fn get_projection_snapshot(
        state: AppState,
        agent_id: &str,
    ) -> (StatusCode, serde_json::Value) {
        let app = crate::http::router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{agent_id}/projection-snapshot"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn observer_snapshots_project_pending_from_queue() -> anyhow::Result<()> {
        use crate::types::{AgentState, Priority, QueueEntryRecord, QueueEntryStatus};

        let (_home, host) = projection_test_host().await;
        let db = host.runtime_db();
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("web"))?;
        let now = chrono::Utc::now();
        for (id, status) in [
            ("queued", QueueEntryStatus::Queued),
            ("interrupted", QueueEntryStatus::Interrupted),
            ("processed", QueueEntryStatus::Processed),
        ] {
            db.queue_entries().upsert(&QueueEntryRecord {
                message_id: format!("observer-{id}"),
                agent_id: "web".into(),
                priority: Priority::Normal,
                status,
                created_at: now,
                updated_at: now,
            })?;
        }
        for legacy in [false, true] {
            if legacy {
                db.connection()?.execute(
                    "UPDATE agent_states
                         SET payload_json = json_set(payload_json, '$.pending', 99)
                         WHERE agent_id = 'web'",
                    [],
                )?;
            }
            let roster = host.agent_roster_snapshot()?;
            let member = roster
                .agents
                .iter()
                .find(|entry| entry.agent.identity.agent_id == "web")
                .unwrap();
            assert_eq!(member.agent.pending, 2, "legacy payload: {legacy}");
            let projection = host.agent_projection_snapshot("web")?.unwrap();
            assert_eq!(projection.agent.pending, 2, "legacy payload: {legacy}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn projection_snapshot_host_rejects_corrupt_agent_state_payload() {
        let (_home, host) = projection_test_host().await;
        let baseline = host.agent_projection_snapshot("web").unwrap().unwrap();
        let cloned = baseline.clone();
        assert_eq!(cloned, baseline);

        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO agent_states (agent_id, status, updated_at, payload_json)
                 VALUES ('web', 'idle', '2026-01-01T00:00:00Z', 'null')
                 ON CONFLICT(agent_id) DO UPDATE SET payload_json = 'null'",
                [],
            )
            .unwrap();
        let error = host.agent_projection_snapshot("web").unwrap_err();
        assert!(
            format!("{error:#}").contains("unreadable projection agent state payload"),
            "{error:#}",
        );
        assert_eq!(cloned.runtime_id, baseline.runtime_id);
    }

    #[tokio::test]
    async fn projection_snapshot_typed_relation_survives_host_and_serialization(
    ) -> anyhow::Result<()> {
        use crate::types::{
            AgentMessagePolicyRecord, AgentMessagePolicyRule, AgentMessagePrincipalKind,
            AgentPolicyEffect,
        };
        let (_home, host) = projection_test_host().await;
        let policy = AgentMessagePolicyRecord {
            agent_id: "web".into(),
            revision: 901,
            default_effect: AgentPolicyEffect::Deny,
            rules: vec![
                AgentMessagePolicyRule {
                    principal_kind: AgentMessagePrincipalKind::SupervisingParent,
                    principal_id: Some("parent-汉字\0\"\\\n".into()),
                    route: Some("route-汉字\0\"\\\n".into()),
                    effect: AgentPolicyEffect::Allow,
                },
                AgentMessagePolicyRule {
                    principal_kind: AgentMessagePrincipalKind::SupervisingParent,
                    principal_id: None,
                    route: None,
                    effect: AgentPolicyEffect::Deny,
                },
            ],
            created_at: chrono::DateTime::from_timestamp_millis(1_760_000_000_123).unwrap(),
        };
        host.runtime_db()
            .agent_canonical_relations()
            .upsert_message_policy(&policy)?;
        let snapshot = host.agent_projection_snapshot("web")?.unwrap();
        assert_eq!(
            snapshot.canonical_relations.message_policy.as_ref(),
            Some(&policy)
        );
        let wire = serde_json::to_vec(&snapshot.canonical_relations)?;
        let decoded: crate::types::AgentCanonicalRelationsProjection =
            serde_json::from_slice(&wire)?;
        assert_eq!(decoded.message_policy.as_ref(), Some(&policy));
        Ok(())
    }

    #[tokio::test]
    async fn projection_snapshot_identity_task_roundtrips_and_rejects_corrupt_task(
    ) -> anyhow::Result<()> {
        use crate::types::{TaskKind, TaskRecord, TaskStatus};
        let (_home, host) = projection_test_host().await;
        let db = host.runtime_db();
        let now = chrono::DateTime::from_timestamp_millis(1_760_000_000_123).unwrap();
        let task = TaskRecord {
            id: "projection-task-汉字".into(),
            agent_id: "web".into(),
            kind: TaskKind::ActorInvocation,
            status: TaskStatus::Running,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("escaped-汉字\0\"\\\n{}[]:,".into()),
            detail: Some(serde_json::json!({"work_item_id": "work-fallback-汉字"})),
            recovery: None,
        };
        db.tasks().upsert(&task)?;
        let mut identity = db.agent_identities().latest("web")?.unwrap();
        identity.delegated_from_task_id = Some(task.id.clone());
        db.agent_identities().upsert(&identity)?;
        let baseline = host.agent_projection_snapshot("web")?.unwrap();
        let wire = serde_json::to_vec(&baseline.canonical_relations)?;
        let decoded: crate::types::AgentCanonicalRelationsProjection =
            serde_json::from_slice(&wire)?;
        assert_eq!(decoded, baseline.canonical_relations);
        let payload = serde_json::to_string(&task)?;
        db.connection()?.execute(
            "UPDATE tasks SET payload_json = 'null' WHERE task_id = ?1",
            [&task.id],
        )?;
        let error = host.agent_projection_snapshot("web").unwrap_err();
        assert!(
            format!("{error:#}").contains("decoding legacy supervision task"),
            "{error:#}"
        );
        db.connection()?.execute(
            "UPDATE tasks SET payload_json = ?1 WHERE task_id = ?2",
            rusqlite::params![payload, task.id],
        )?;
        assert_eq!(host.agent_projection_snapshot("web")?, Some(baseline));
        Ok(())
    }

    #[tokio::test]
    async fn projection_snapshot_legacy_relation_ids_project_lineage_and_supervision(
    ) -> anyhow::Result<()> {
        use crate::types::{
            AgentCanonicalRelationsProjection, AgentCanonicalValueSource, AgentOwnership,
            AgentSupervisionState, TaskKind, TaskRecord, TaskStatus,
        };
        let (_home, host) = projection_test_host().await;
        host.create_named_agent("parent", None).await?;
        let db = host.runtime_db();
        let mut identity = db.agent_identities().latest("web")?.unwrap();
        identity.parent_agent_id = Some("parent".into());
        identity.lineage_parent_agent_id = Some("parent".into());
        identity.ownership = Some(AgentOwnership::ParentSupervised);
        identity.delegated_from_task_id = Some("legacy-task-汉字".into());
        db.agent_identities().upsert(&identity)?;
        db.tasks().upsert(&TaskRecord {
            id: "legacy-task-汉字".into(),
            agent_id: "parent".into(),
            kind: TaskKind::ChildAgentTask,
            status: TaskStatus::Running,
            created_at: identity.created_at,
            updated_at: identity.updated_at,
            parent_message_id: None,
            work_item_id: Some("legacy-work-汉字\0\"\\\n".into()),
            summary: None,
            detail: Some(serde_json::json!({"child_agent_id": "web"})),
            recovery: None,
        })?;
        db.connection()?.execute_batch(
            "DELETE FROM agent_lineages WHERE child_agent_id = 'web';
                 DELETE FROM agent_supervisions WHERE child_agent_id = 'web';",
        )?;
        let baseline = host.agent_projection_snapshot("web")?.unwrap();
        let expected = &baseline.canonical_relations;
        assert_eq!(
            expected.sources.lineage,
            Some(AgentCanonicalValueSource::Legacy)
        );
        assert_eq!(
            expected.sources.supervision,
            Some(AgentCanonicalValueSource::Legacy)
        );
        assert_eq!(expected.lineage.as_ref().unwrap().parent_agent_id, "parent");
        let supervision = expected.supervision.as_ref().unwrap();
        assert_eq!(supervision.supervision_id, "legacy:legacy-task-汉字");
        assert_eq!(supervision.supervisor_agent_id, "parent");
        assert_eq!(supervision.child_agent_id, "web");
        assert_eq!(
            supervision.delegated_from_task_id.as_deref(),
            Some("legacy-task-汉字")
        );
        assert_eq!(
            supervision.delegated_from_work_item_id.as_deref(),
            Some("legacy-work-汉字\0\"\\\n")
        );
        assert_eq!(supervision.state, AgentSupervisionState::Active);
        let wire = serialize_json(
            "/agents/{agent_id}/projection-snapshot",
            &baseline.canonical_relations,
        )
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let decoded: AgentCanonicalRelationsProjection = serde_json::from_slice(&wire)?;
        assert_eq!(decoded, *expected);
        Ok(())
    }

    #[tokio::test]
    async fn legacy_policy_moves_through_host_and_http() -> anyhow::Result<()> {
        use crate::types::{
            AgentCanonicalDurability, AgentCanonicalRelationsProjection, AgentCanonicalValueSource,
            AgentLifecycleAttachment,
        };
        let (_home, host) = projection_test_host().await;
        host.runtime_db().connection()?.execute_batch(
            "DELETE FROM agent_durability_records WHERE agent_id = 'web';
                 DELETE FROM agent_lifecycle_attachment_records WHERE agent_id = 'web';
                 DELETE FROM agent_capability_policy_rules WHERE agent_id = 'web';
                 DELETE FROM agent_capability_policy_records WHERE agent_id = 'web';
                 DELETE FROM agent_message_policy_rules WHERE agent_id = 'web';
                 DELETE FROM agent_message_policy_records WHERE agent_id = 'web';",
        )?;
        let baseline = host.agent_projection_snapshot("web")?.unwrap();
        let expected = &baseline.canonical_relations;
        assert_eq!(expected.agent_id, "web");
        for source in [
            expected.sources.durability,
            expected.sources.lifecycle_attachment,
            expected.sources.capability_policy,
            expected.sources.message_policy,
        ] {
            assert_eq!(source, Some(AgentCanonicalValueSource::Legacy));
        }
        assert_eq!(
            expected.durability.as_ref().unwrap().durability,
            AgentCanonicalDurability::Persistent
        );
        assert_eq!(
            expected.lifecycle_attachment.as_ref().unwrap().attachment,
            AgentLifecycleAttachment::Independent
        );
        assert_eq!(expected.capability_policy.as_ref().unwrap().rules.len(), 6);
        assert_eq!(expected.message_policy.as_ref().unwrap().rules.len(), 2);
        let wire = serialize_json(
            "/agents/{agent_id}/projection-snapshot",
            &baseline.canonical_relations,
        )
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let decoded: AgentCanonicalRelationsProjection = serde_json::from_slice(&wire)?;
        assert_eq!(decoded, *expected);
        let (status, body) = get_projection_snapshot(AppState::for_tcp(host), "web").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let served: AgentCanonicalRelationsProjection =
            serde_json::from_value(body["projection"]["relations"].clone())?;
        assert_eq!(served, decoded);
        Ok(())
    }

    #[tokio::test]
    async fn relation_diagnostics_survive_host_http_and_failure() -> anyhow::Result<()> {
        use crate::types::{AgentCanonicalRelationsProjection, AgentCanonicalResolution};
        let (_home, host) = projection_test_host().await;
        host.runtime_db().connection()?.execute(
            "UPDATE agent_identities SET payload_json = json_set(
                   payload_json, '$.profile_preset', 'private_child',
                   '$.durability', 'ephemeral') WHERE agent_id = 'web'",
            [],
        )?;
        let baseline = host.agent_projection_snapshot("web")?.unwrap();
        assert_eq!(
            baseline.canonical_relations.resolution,
            AgentCanonicalResolution::Contradictory
        );
        let details: Vec<_> = baseline
            .canonical_relations
            .issues
            .iter()
            .map(|issue| issue.detail.as_str())
            .collect();
        assert_eq!(
            details,
            [
                "private_child legacy preset has no lifecycle ownership evidence",
                "canonical durability differs from explicit legacy durability",
            ]
        );
        let wire = serialize_json(
            "/agents/{agent_id}/projection-snapshot",
            &baseline.canonical_relations,
        )
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let decoded: AgentCanonicalRelationsProjection = serde_json::from_slice(&wire)?;
        assert_eq!(decoded, baseline.canonical_relations);
        host.runtime_db().connection()?.execute(
            "INSERT INTO agent_states (agent_id, status, updated_at, payload_json)
                 VALUES ('web', 'idle', '2026-01-01T00:00:00Z', 'null')
                 ON CONFLICT(agent_id) DO UPDATE SET payload_json = 'null'",
            [],
        )?;
        let error = host.agent_projection_snapshot("web").unwrap_err();
        assert!(format!("{error:#}").contains("unreadable projection agent state payload"));
        host.runtime_db()
            .connection()?
            .execute("DELETE FROM agent_states WHERE agent_id = 'web'", [])?;
        let (status, body) = get_projection_snapshot(AppState::for_tcp(host), "web").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let served: AgentCanonicalRelationsProjection =
            serde_json::from_value(body["projection"]["relations"].clone())?;
        assert_eq!(served, decoded);
        Ok(())
    }

    #[tokio::test]
    async fn projection_snapshot_serves_anchors_at_one_boundary() {
        let (_home, host) = projection_test_host().await;
        let mut work_item_record = crate::types::WorkItemRecord::new(
            "web",
            "objective",
            crate::types::WorkItemState::Open,
        );
        work_item_record.id = "work-http".to_string();
        work_item_record.revision = 7;
        work_item_record.plan_status = crate::types::WorkItemPlanStatus::Ready;
        let work_item_payload = serde_json::to_string(&work_item_record).unwrap();
        let connection = host.runtime_db().connection().unwrap();
        connection
            .execute(
                "INSERT INTO work_items (
                        work_item_id, agent_id, state, objective, plan_status, revision,
                        current_focus, created_at, updated_at, payload_json
                     ) VALUES (
                        'work-http', 'web', 'open', 'objective', 'ready', 7, 1,
                        '2026-02-01T00:00:00.000Z', '2026-02-02T00:00:00.000Z', ?1)",
                [&work_item_payload],
            )
            .unwrap();
        connection
                .execute(
                    "INSERT INTO messages (
                        evidence_id, agent_id, created_at, kind, payload_json
                     ) VALUES ('msg-http', 'web', '2026-02-01T00:00:00.000Z', 'operator_prompt', '{}')",
                    [],
                )
                .unwrap();
        connection
            .execute(
                "INSERT INTO transcript_entries (
                        evidence_id, agent_id, created_at, kind, payload_json
                     ) VALUES ('te-http', 'web', '2026-02-01T00:00:00.000Z', 'assistant', '{}')",
                [],
            )
            .unwrap();
        connection
                .execute(
                    "INSERT INTO briefs (
                        evidence_id, agent_id, created_event_seq, created_at, kind, preview, payload_json
                     ) VALUES ('brief-http', 'web', 1, '2026-02-01T00:00:00.000Z', 'result', 'preview', '{}')",
                    [],
                )
                .unwrap();
        drop(connection);
        host.runtime_db()
            .audit_events()
            .append(
                Some("web"),
                &crate::types::AuditEvent::legacy(
                    "projection_http_event",
                    serde_json::json!({ "index": 1 }),
                ),
            )
            .unwrap();
        host.runtime_db()
            .audit_events()
            .append(
                Some("web"),
                &crate::types::AuditEvent::legacy(
                    "projection_http_event",
                    serde_json::json!({ "index": 2 }),
                ),
            )
            .unwrap();

        let (status, body) = get_projection_snapshot(AppState::for_tcp(host), "web").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["contract_version"],
            AGENT_PROJECTION_SNAPSHOT_CONTRACT_VERSION
        );
        assert_eq!(body["agent_id"], "web");
        let head = body["event_head_seq"].as_u64().unwrap();
        assert!(head >= 2);
        // One committed view: the boundary equals the head it read.
        assert_eq!(body["snapshot_through_seq"].as_u64().unwrap(), head);
        assert_eq!(body["oldest_retained_seq"].as_u64(), Some(0));
        assert!(body["visibility_scope_id"]
            .as_str()
            .is_some_and(|scope| scope.starts_with("vscope1_")));
        let projection = &body["projection"];
        assert_eq!(projection["agent"]["identity"]["agent_id"], "web");
        let work_item = &projection["current_work_item"];
        assert_eq!(work_item["work_item_id"], "work-http");
        assert_eq!(work_item["state"], "open");
        assert_eq!(work_item["plan_status"], "ready");
        assert_eq!(work_item["revision"], 7);
        assert_eq!(projection["conversation"]["latest_message_id"], "msg-http");
        assert_eq!(
            projection["conversation"]["latest_transcript_entry_id"],
            "te-http"
        );
        assert_eq!(projection["latest_brief"]["brief_id"], "brief-http");
        assert_eq!(
            projection["latest_brief"]["created_event_seq"],
            serde_json::json!(1)
        );
        let references = projection["hydration_references"]
            .as_array()
            .expect("hydration references");
        let keyed: Vec<(String, String)> = references
            .iter()
            .map(|reference| {
                (
                    reference["record_kind"].as_str().unwrap().to_string(),
                    reference["record_id"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert!(keyed.contains(&("message".into(), "msg-http".into())));
        assert!(keyed.contains(&("transcript_entry".into(), "te-http".into())));
        assert!(keyed.contains(&("brief".into(), "brief-http".into())));
        assert_eq!(
            projection["hydration_tombstones"].as_array().map(Vec::len),
            Some(0)
        );
    }

    #[tokio::test]
    async fn projection_snapshot_replays_only_events_after_boundary() {
        let (_home, host) = projection_test_host().await;
        // Identity-only membership: no runtime activation, so the only
        // events for this Agent are the ones appended below.
        host.runtime_db()
            .agent_identities()
            .upsert(&crate::types::AgentIdentityRecord::new(
                "quiet",
                crate::types::AgentKind::Named,
                crate::types::AgentVisibility::Public,
                crate::types::AgentOwnership::SelfOwned,
                crate::types::AgentProfilePreset::PublicNamed,
                None,
                None,
            ))
            .unwrap();
        host.runtime_db()
            .audit_events()
            .append(
                Some("quiet"),
                &crate::types::AuditEvent::legacy("before_boundary", serde_json::json!({})),
            )
            .unwrap();
        let (status, body) =
            get_projection_snapshot(AppState::for_tcp(host.clone()), "quiet").await;
        assert_eq!(status, StatusCode::OK);
        let boundary = body["snapshot_through_seq"].as_u64().unwrap();
        let replayable: i64 = host
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = 'quiet' AND event_seq <= ?1",
                [boundary as i64],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(replayable, boundary as i64);
        // A later event stays readable through the raw page cursor.
        host.runtime_db()
            .audit_events()
            .append(
                Some("quiet"),
                &crate::types::AuditEvent::legacy("after_boundary", serde_json::json!({})),
            )
            .unwrap();
        let after: i64 = host
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = 'quiet' AND event_seq > ?1",
                [boundary as i64],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(after, 1);
    }

    #[tokio::test]
    async fn projection_snapshot_authorizes_before_serving() {
        let (_home, host) = projection_test_host().await;
        let mut state = AppState::for_tcp(host);
        state.require_control_token = true;
        let (status, body) = get_projection_snapshot(state, "web").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "auth_required");
        assert!(body.get("projection").is_none());
        assert!(body.get("runtime_id").is_none());
    }

    #[tokio::test]
    async fn projection_snapshot_gates_on_durable_capability_verification() {
        let (_home, host) = projection_test_host().await;
        let mut state = AppState::for_tcp(host.clone());
        state.projection_gate =
            Arc::new(crate::http::ProjectionGate::new(1, Duration::from_secs(60)));
        let (status, _body) = get_projection_snapshot(state.clone(), "web").await;
        assert_eq!(status, StatusCode::OK);
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE observer_sync_capability_verifications
                     SET verified = 0 WHERE capability = 'projection_snapshot_verified'",
                [],
            )
            .unwrap();
        let (status, body) = get_projection_snapshot(state, "web").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["code"], "capability_unavailable");
        assert!(body.get("projection").is_none());
    }

    #[tokio::test]
    async fn projection_snapshot_serves_active_subagents_but_hides_inactive_ids() {
        let (_home, host) = projection_test_host().await;
        let mut private = AgentIdentityRecord::new(
            "child-secret",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some("web".into()),
            None,
        );
        private.status = crate::types::AgentRegistryStatus::Active;
        host.append_agent_identity(&private).unwrap();
        host.runtime_db()
            .audit_events()
            .append(
                Some("child-secret"),
                &crate::types::AuditEvent::legacy(
                    "private_child_event",
                    serde_json::json!({ "secret": true }),
                ),
            )
            .unwrap();

        let (unknown_status, unknown_body) =
            get_projection_snapshot(AppState::for_tcp(host.clone()), "never-existed").await;
        assert_eq!(unknown_status, StatusCode::NOT_FOUND);
        assert_eq!(unknown_body["code"], "agent_not_found");
        // The not-found shape carries no runtime, epoch, or scope facts.
        assert!(unknown_body.get("runtime_id").is_none());
        assert!(unknown_body.get("event_log_epoch").is_none());
        assert!(unknown_body.get("visibility_scope_id").is_none());

        let mut state = AppState::for_tcp(host.clone());
        state.require_control_token = true;
        let (status, body) = get_projection_snapshot(state, "child-secret").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.get("projection").is_none());

        let (status, body) =
            get_projection_snapshot(AppState::for_tcp(host.clone()), "child-secret").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["agent_id"], "child-secret");
        assert_eq!(body["projection"]["agent"]["identity"]["can_rename"], true);

        let app = crate::http::router(AppState::for_tcp(host.clone()));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/control/agents/child-secret/detail")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        let before: AgentDetail = serde_json::from_slice(&bytes).unwrap();
        assert!(before.identity.can_rename);
        let before_revision = private.revision;

        let response = app
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/api/control/agents/child-secret/name")
                    .header("content-type", "application/json")
                    .header("x-holon-caller-agent-id", "web")
                    .body(Body::from(r#"{"name":"feat/child: review"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        let renamed: AgentDetail = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(renamed.name.as_deref(), Some("feat/child: review"));
        let event = host
            .runtime_db()
            .audit_events()
            .recent(Some("child-secret"), 20)
            .unwrap()
            .into_iter()
            .find(|event| event.kind == "agent_renamed")
            .unwrap();
        assert!(event.data.get("previous_name").is_some_and(|v| v.is_null()));
        assert_eq!(event.data["name"], "feat/child: review");
        assert_eq!(event.data["caller"], "web");

        assert!(matches!(
            host.get_public_agent_for_external_ingress("child-secret")
                .await,
            Err(holon_runtime::host::PublicAgentError::Private { .. })
        ));

        let mut private = host.agent_identity_record("child-secret").unwrap().unwrap();
        assert_eq!(private.revision, before_revision + 1);
        private.status = crate::types::AgentRegistryStatus::Deleted;
        host.append_agent_identity(&private).unwrap();
        let (deleted_status, deleted_body) =
            get_projection_snapshot(AppState::for_tcp(host), "child-secret").await;
        assert_eq!(deleted_status, unknown_status);
        assert_eq!(deleted_body, unknown_body);
    }

    #[tokio::test]
    async fn projection_snapshot_serialized_size_limit_rejects_response() {
        let (_home, host) = projection_test_host().await;
        let mut state = AppState::for_tcp(host);
        state.projection_snapshot_limits.max_serialized_bytes = 16;
        let (status, body) = get_projection_snapshot(state, "web").await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body["code"], "projection_snapshot_too_large");
        assert!(body.get("projection").is_none());
    }

    #[tokio::test]
    async fn projection_snapshot_assembly_failure_fails_whole_response() {
        let (_home, host) = projection_test_host().await;
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE agent_states SET payload_json = '{not json' WHERE agent_id = 'web'",
                [],
            )
            .unwrap();
        let (status, body) = get_projection_snapshot(AppState::for_tcp(host), "web").await;
        assert!(status.is_server_error(), "unexpected status {status}");
        assert_eq!(body["ok"], false);
        // All-or-nothing: no partial projection is ever serialized.
        assert!(body.get("projection").is_none());
        assert!(body.get("runtime_id").is_none());
    }
}
