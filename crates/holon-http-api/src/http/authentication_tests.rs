use super::*;
use axum::{
    body::to_bytes,
    http::{header::ORIGIN, Request},
};
use std::sync::mpsc;
use tower::ServiceExt;

/// Real wall-clock budget for holding the entire reader pool.
///
/// Readiness waits on an OS thread plus a storage read checkout, neither of
/// which a paused Tokio clock can accelerate, so a host starved by parallel
/// test load must be given far more than the previous five seconds. The pool
/// keeps the small checkout budget that makes the requests under test fail
/// fast, so the fixture also re-attempts a missed checkout within this budget
/// instead of widening the budget the product path observes.
const HELD_READER_READY_BUDGET: Duration = Duration::from_secs(60);

/// Hold the actual host's entire reader pool until this guard is dropped.
/// The worker threads do not depend on the request's Tokio executor.
struct HeldReaders {
    releases: Vec<mpsc::Sender<()>>,
    workers: Vec<std::thread::JoinHandle<anyhow::Result<()>>>,
}

#[tokio::test]
async fn local_actor_logout_and_pairing_preserve_storage_errors() {
    let (_home, mut host) = tests::control_token_test_host();
    host.configure_reader_pool_for_tests(4, Duration::from_millis(100))
        .unwrap();
    let secret = issue_session(&host);
    let state = AppState::for_tcp(host.clone());
    let app = router(state.clone());
    let held = HeldReaders::new(host.runtime_db());
    for (method, uri) in [
        ("GET", "/api/auth/session/me"),
        ("POST", "/api/auth/session/logout"),
        ("POST", "/api/auth/pairing/issue"),
    ] {
        assert_db_busy(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(COOKIE, format!("holon_session={secret}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
    }
    drop(held);
    let mut headers = HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("holon_session={secret}")).unwrap(),
    );
    assert!(authenticate_session(&headers, &state).is_ok());
}

#[tokio::test]
async fn oidc_api_and_html_preserve_storage_errors_without_login_redirect() {
    let (_home, mut host, secret) = tests::oidc_test_host_with_session();
    host.configure_reader_pool_for_tests(4, Duration::from_millis(100))
        .unwrap();
    let app = router(AppState::for_tcp(host.clone()));
    let held = HeldReaders::new(host.runtime_db());
    for uri in ["/api/status", "/"] {
        assert_db_busy(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header(ACCEPT, "text/html")
                        .header(COOKIE, format!("holon_session={secret}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
    }
    drop(held);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/auth/session/me")
                .header(COOKIE, format!("holon_session={secret}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn origin_bearer_session_checkout_failure_is_not_csrf_rejection() {
    let (_home, mut host) = tests::control_token_test_host_with_origin_guard();
    host.configure_reader_pool_for_tests(4, Duration::from_millis(100))
        .unwrap();
    let secret = issue_session(&host);
    let app = router(AppState::for_tcp(host.clone()));
    let held = HeldReaders::new(host.runtime_db());
    assert_db_busy(
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/pairing/issue")
                .header(AUTHORIZATION, format!("Bearer {secret}"))
                .header(COOKIE, "holon_session=invalid-cookie")
                .header(ORIGIN, "https://attacker.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    drop(held);
}

impl HeldReaders {
    /// Check out one pooled reader and keep it until the returned sender fires.
    ///
    /// A checkout can fail fast with the pool's small budget when the thread
    /// starting here is starved, so the caller re-attempts inside its own
    /// wall-clock budget.
    fn hold_one(
        db: &crate::runtime_db::RuntimeDb,
        ready_budget: Duration,
    ) -> Result<
        (
            mpsc::Sender<()>,
            std::thread::JoinHandle<anyhow::Result<()>>,
        ),
        String,
    > {
        let db = db.clone();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            db.read_for_http_test(|_| {
                ready_tx.send(())?;
                release_rx.recv_timeout(Duration::from_secs(30))?;
                Ok(())
            })
        });
        match ready_rx.recv_timeout(ready_budget) {
            Ok(()) => Ok((release_tx, worker)),
            Err(error) => {
                let checkout = worker
                    .join()
                    .expect("held-reader worker must not panic")
                    .err()
                    .map(|error| format!("{error:#}"))
                    .unwrap_or_else(|| "worker exited without a ready signal".to_string());
                Err(format!("{error} / {checkout}"))
            }
        }
    }

    fn new(db: &crate::runtime_db::RuntimeDb) -> Self {
        let capacity = db.reader_pool_stats_for_tests().capacity;
        assert!(capacity > 0);
        let mut held = Self {
            releases: Vec::new(),
            workers: Vec::new(),
        };
        let began = std::time::Instant::now();
        while held.workers.len() < capacity as usize {
            match Self::hold_one(db, HELD_READER_READY_BUDGET.saturating_sub(began.elapsed())) {
                Ok((release, worker)) => {
                    held.releases.push(release);
                    held.workers.push(worker);
                }
                Err(missed) => {
                    // A starved thread can miss the pool's small checkout
                    // budget on its own; retry until this fixture's budget is
                    // gone, then report why the last attempt failed.
                    assert!(
                        began.elapsed() < HELD_READER_READY_BUDGET,
                        "held reader pool not ready after {:?}: {missed}",
                        began.elapsed(),
                    );
                }
            }
        }
        held
    }
}

impl Drop for HeldReaders {
    fn drop(&mut self) {
        for release in self.releases.drain(..) {
            let _ = release.send(());
        }
        for worker in self.workers.drain(..) {
            let result = worker.join();
            if !std::thread::panicking() {
                result.unwrap().unwrap();
            }
        }
    }
}

#[tokio::test]
async fn peer_management_matches_ordinary_control_admission() {
    let (_home, host) = tests::control_token_test_host();
    let session = issue_session(&host);
    let (_oidc_home, oidc, oidc_secret) = tests::oidc_test_host_with_session();
    let mut local = AppState::for_tcp(host.clone());
    local.require_control_token = false;
    for (state, credential, admitted) in [
        (AppState::for_unix(host.clone()), None, true),
        (local, None, true),
        (AppState::for_tcp(host.clone()), None, false),
        (AppState::for_tcp(host.clone()), Some("invalid"), false),
        (AppState::for_tcp(host.clone()), Some("secret"), true),
        (AppState::for_tcp(host), Some(session.as_str()), true),
        (AppState::for_tcp(oidc.clone()), Some("invalid"), false),
        (AppState::for_tcp(oidc), Some(oidc_secret.as_str()), true),
    ] {
        let app = router(state);
        // A missing target makes the business result deterministic without
        // executing a recovery or modifying any existing agent.
        for caller in [None, Some("peer-a"), Some("peer-b")] {
            for (method, path, body) in [
                ("GET", "timezone", ""),
                ("GET", "queue/dispositions", ""),
                (
                    "POST",
                    "queue/dead-letters/missing/ack",
                    r#"{"identity_incarnation":1}"#,
                ),
                ("POST", "quarantine/retry", "{}"),
                ("POST", "workspace/exit", "{}"),
                (
                    "POST",
                    "workspace/exit",
                    r#"{"confirm_agent_home_recovery":true}"#,
                ),
            ] {
                let mut req = Request::builder()
                    .method(method)
                    .uri(format!("/api/control/agents/peer-b/{path}"))
                    .header(CONTENT_TYPE, "application/json");
                if let Some(id) = caller {
                    req = req.header("x-holon-caller-agent-id", id);
                }
                if let Some(token) = credential {
                    req = req.header(AUTHORIZATION, format!("Bearer {token}"));
                }
                let response = app
                    .clone()
                    .oneshot(req.body(axum::body::Body::from(body)).unwrap())
                    .await
                    .unwrap();
                let status = response.status();
                if admitted {
                    assert!(
                        !matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
                        "{path}: {status}"
                    );
                } else {
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
                }
            }
        }
    }
}

fn issue_session(host: &RuntimeHost) -> String {
    let now = Utc::now();
    let authentication = host.runtime_db().authentication();
    authentication
        .upsert_user(&crate::authentication::AuthUserRecord {
            user_id: "storage-error-user".into(),
            issuer: "https://issuer.example".into(),
            subject: "storage-error-subject".into(),
            display_name: None,
            email: None,
            created_at: now,
            updated_at: now,
            disabled_at: None,
        })
        .unwrap();
    let secret = "storage-error-session".to_string();
    authentication
        .create_session(&crate::authentication::AuthSessionRecord {
            session_digest: crate::authentication::digest_secret(&secret),
            user_id: "storage-error-user".into(),
            auth_method: "oidc".into(),
            created_at: now,
            expires_at: None,
            last_seen_at: now,
            revoked_at: None,
        })
        .unwrap();
    secret
}

async fn assert_db_busy(response: AxumResponse) {
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!response.headers().contains_key(LOCATION));
    assert!(!response.headers().contains_key(SET_COOKIE));
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["code"], "runtime_db_busy");
    assert_eq!(body["domain"], "storage");
    assert_eq!(body["retryable"], true);
    assert_eq!(body["context"]["operation"], "reader pool checkout");
    assert!(!body["error"]
        .as_str()
        .unwrap()
        .contains("missing Authorization header"));
}

#[tokio::test]
async fn cookie_only_reader_checkout_failure_remains_storage_error() {
    let (_home, mut host) = tests::control_token_test_host();
    host.configure_reader_pool_for_tests(4, Duration::from_millis(100))
        .unwrap();
    let secret = issue_session(&host);
    let _runtime = host.default_runtime().await.unwrap();
    let uri = format!("/api/agents/{}/events", host.config().default_agent_id);
    let app = router(AppState::for_tcp(host.clone()));
    let request = || {
        Request::builder()
            .uri(&uri)
            .header(COOKIE, format!("holon_session={secret}"))
            .body(Body::empty())
            .unwrap()
    };
    let held = HeldReaders::new(host.runtime_db());
    assert_db_busy(app.clone().oneshot(request()).await.unwrap()).await;
    drop(held);
    assert_eq!(
        app.oneshot(request()).await.unwrap().status(),
        StatusCode::OK
    );
}

fn session_headers(secret: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("holon_session={secret}")).unwrap(),
    );
    headers
}

#[test]
fn session_fallback_only_continues_after_credential_rejection() {
    let (_home, host) = tests::control_token_test_host();
    let secret = issue_session(&host);
    let state = AppState::for_tcp(host);
    let session = authenticate_session(&session_headers(&secret), &state).unwrap();
    let credentials = || ["bearer".to_string(), "cookie".to_string()];
    let mut attempted = Vec::new();
    let result = authenticate_session_credentials(credentials(), |credential| {
        attempted.push(credential.to_string());
        if credential == "bearer" {
            Err(AuthenticationError::Rejected("stale bearer"))
        } else {
            Ok(session.clone())
        }
    });
    assert_eq!(result.unwrap(), session);
    assert_eq!(attempted, ["bearer", "cookie"]);

    attempted.clear();
    let error = authenticate_session_credentials(credentials(), |credential| {
        attempted.push(credential.to_string());
        Err(AuthenticationError::Infrastructure(
            crate::runtime_db::RuntimeDbRetryableError::new(
                "reader pool checkout",
                std::path::Path::new("runtime.sqlite"),
                "pool occupied",
            )
            .into(),
        ))
    })
    .unwrap_err();
    assert_eq!(attempted, ["bearer"]);
    let (status, Json(body)) = authentication_error_response(error);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "runtime_db_busy");
    assert_eq!(body["context"]["operation"], "reader pool checkout");
}

#[test]
fn local_static_token_and_independent_admission_keep_their_boundaries() {
    let (_home, mut host) = tests::control_token_test_host();
    host.configure_reader_pool_for_tests(4, Duration::from_millis(100))
        .unwrap();
    let secret = issue_session(&host);
    let state = AppState::for_tcp(host.clone());
    let held = HeldReaders::new(host.runtime_db());
    let mut headers = session_headers(&secret);
    assert!(matches!(
        authorize_control(&headers, &state),
        Err(AuthenticationError::Infrastructure(_))
    ));
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer wrong"));
    assert!(matches!(
        authorize_control(&headers, &state),
        Err(AuthenticationError::Infrastructure(_))
    ));
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
    assert!(authorize_control(&headers, &state).is_ok());
    // Admission by the static token does not bypass the existing cookie actor check.
    assert!(matches!(
        control_actor(&headers, &state),
        Err(AuthenticationError::Infrastructure(_))
    ));
    headers.remove(COOKIE);
    assert!(authorize_control(&headers, &state).is_ok());
    assert_eq!(
        control_actor(&headers, &state).unwrap(),
        ControlActor::LocalControl
    );
    headers.remove(AUTHORIZATION);
    headers.extend(session_headers(&secret));
    let mut open_state = state.clone();
    open_state.require_control_token = false;
    assert!(authorize_control(&headers, &open_state).is_ok());
    assert!(authorize_control(&headers, &AppState::for_unix(host)).is_ok());
    drop(held);

    for authorization in [None, Some("Bearer wrong"), Some("bearer secret")] {
        let mut headers = HeaderMap::new();
        if let Some(value) = authorization {
            headers.insert(AUTHORIZATION, HeaderValue::from_static(value));
        }
        let error = authorize_control(&headers, &state).unwrap_err();
        assert!(matches!(error, AuthenticationError::Rejected(_)));
        assert_eq!(
            authentication_error_response(error).0,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[test]
fn unhealthy_session_user_lookup_keeps_sqlite_sources() {
    let sql = "ALTER TABLE auth_users RENAME TO unavailable_auth_users";
    let expected_context = "looking up authenticated user by id";
    let (_home, host) = tests::control_token_test_host();
    let secret = issue_session(&host);
    host.runtime_db()
        .transaction(|tx| Ok(tx.execute_batch(sql)?))
        .unwrap();
    let state = AppState::for_tcp(host);
    let AuthenticationError::Infrastructure(source) =
        authenticate_session(&session_headers(&secret), &state).unwrap_err()
    else {
        panic!("database failure must not become a credential rejection");
    };
    assert!(source.downcast_ref::<rusqlite::Error>().is_some());
    assert!(format!("{source:#}").contains(expected_context));
    assert!(!describe_runtime_error(&source).source_chain.is_empty());
    let (status, Json(body)) =
        authentication_error_response(AuthenticationError::Infrastructure(source));
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["retryable"], false);
    assert_ne!(body["code"], "auth_required");
    assert_ne!(body["code"], "runtime_db_busy");
}

#[tokio::test]
async fn session_admission_never_writes_and_shutdown_saves_shared_activity() {
    let (_home, host) = tests::control_token_test_host();
    let secret = issue_session(&host);
    let digest = crate::authentication::digest_secret(&secret);
    let persisted = host
        .runtime_db()
        .authentication()
        .find_session(&digest)
        .unwrap()
        .unwrap();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_session_touch BEFORE UPDATE OF last_seen_at
             ON auth_sessions BEGIN SELECT RAISE(ABORT, 'session touch unavailable'); END",
            )?;
            Ok(())
        })
        .unwrap();
    let writer = host
        .runtime_db()
        .reader_pool_writer_weak_for_tests()
        .upgrade()
        .unwrap();
    let before = writer.write_channel_admissions_for_tests().unwrap();
    let tcp = AppState::for_tcp(host.clone());
    let other_listener = AppState::for_tcp(host.clone());
    host.spawn_daemon_session_activity();
    let mut latest = persisted.last_seen_at;
    for state in [&tcp, &other_listener].into_iter().cycle().take(100) {
        latest = authenticate_session(&session_headers(&secret), state)
            .unwrap()
            .last_seen_at;
    }
    assert_eq!(writer.write_channel_admissions_for_tests().unwrap(), before);
    assert_eq!(
        host.runtime_db()
            .authentication()
            .find_session(&digest)
            .unwrap()
            .unwrap()
            .last_seen_at,
        persisted.last_seen_at
    );
    assert!(host.shutdown_daemon_session_activity().await.is_err());
    assert!(authenticate_session(&session_headers(&secret), &tcp).is_ok());
    host.runtime_db()
        .transaction(|tx| {
            tx.execute_batch("DROP TRIGGER fail_session_touch")?;
            Ok(())
        })
        .unwrap();
    host.shutdown_daemon_session_activity().await.unwrap();
    assert!(
        host.runtime_db()
            .authentication()
            .find_session(&digest)
            .unwrap()
            .unwrap()
            .last_seen_at
            .timestamp_millis()
            >= latest.timestamp_millis()
    );
    host.runtime_db()
        .authentication()
        .revoke_session(&digest, Utc::now())
        .unwrap();
    assert!(matches!(
        authenticate_session(&session_headers(&secret), &other_listener),
        Err(AuthenticationError::Rejected(_)),
    ));
}

#[tokio::test]
async fn failed_activity_save_does_not_block_listener_shutdown_or_final_retry() {
    let (_home, host) = tests::control_token_test_host();
    let secret = issue_session(&host);
    let digest = crate::authentication::digest_secret(&secret);
    let persisted = host
        .runtime_db()
        .authentication()
        .find_session(&digest)
        .unwrap()
        .unwrap();
    let service = RuntimeServiceHandle::new(host.config().as_ref()).unwrap();
    let mut shutdown = service.shutdown_signal();
    let state = AppState::for_tcp(host.clone());
    tokio::time::sleep(Duration::from_millis(5)).await;
    let admitted = authenticate_session(&session_headers(&secret), &state).unwrap();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_shutdown_activity BEFORE UPDATE OF last_seen_at
            ON auth_sessions BEGIN SELECT RAISE(ABORT,'shutdown activity unavailable'); END",
            )?;
            Ok(())
        })
        .unwrap();
    host.spawn_daemon_session_activity();

    graceful_runtime_shutdown(&host, &service).await.unwrap();
    assert!(
        *shutdown.borrow_and_update(),
        "listeners must receive the shutdown signal"
    );
    assert_eq!(
        host.runtime_db()
            .authentication()
            .find_session(&digest)
            .unwrap()
            .unwrap()
            .last_seen_at,
        persisted.last_seen_at,
    );
    host.runtime_db()
        .transaction(|tx| {
            tx.execute_batch("DROP TRIGGER fail_shutdown_activity")?;
            Ok(())
        })
        .unwrap();
    // Host's cached result must allow the final serve cleanup to run after recovery.
    graceful_runtime_shutdown(&host, &service).await.unwrap();
    host.shutdown_daemon_session_activity().await.unwrap();
    assert_eq!(
        host.runtime_db()
            .authentication()
            .find_session(&digest)
            .unwrap()
            .unwrap()
            .last_seen_at
            .timestamp_millis(),
        admitted.last_seen_at.timestamp_millis(),
    );
}

#[tokio::test]
async fn short_idle_policy_checkpoints_in_background_without_request_writes() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"},"auth":{"session":{"idle_ttl_seconds":1}}}"#,
    )
    .unwrap();
    let config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("done")),
    )
    .unwrap();
    let secret = issue_session(&host);
    let digest = crate::authentication::digest_secret(&secret);
    let state = AppState::for_tcp(host.clone());
    tokio::time::sleep(Duration::from_millis(5)).await;
    let admitted = authenticate_session(&session_headers(&secret), &state).unwrap();
    host.spawn_daemon_session_activity();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let saved = host
                .runtime_db()
                .authentication()
                .find_session(&digest)
                .unwrap()
                .unwrap();
            if saved.last_seen_at.timestamp_millis() == admitted.last_seen_at.timestamp_millis() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    host.shutdown_daemon_session_activity().await.unwrap();
    let writer = host
        .runtime_db()
        .reader_pool_writer_weak_for_tests()
        .upgrade()
        .unwrap();
    let before = writer.write_channel_admissions_for_tests().unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(writer.write_channel_admissions_for_tests().unwrap(), before);
}

#[test]
fn cached_activity_does_not_override_durable_session_rejection() {
    for sql in [
        "UPDATE auth_sessions SET expires_at = '2000-01-01T00:00:00Z'",
        "UPDATE auth_sessions SET revoked_at = '2000-01-01T00:00:00Z'",
        "UPDATE auth_users SET disabled_at = '2000-01-01T00:00:00Z'",
    ] {
        let (_home, host) = tests::control_token_test_host();
        let secret = issue_session(&host);
        let state = AppState::for_tcp(host.clone());
        let headers = session_headers(&secret);
        assert!(authenticate_session(&headers, &state).is_ok());
        host.runtime_db()
            .transaction(|tx| Ok(tx.execute_batch(sql)?))
            .unwrap();
        assert!(matches!(
            authenticate_session(&headers, &state),
            Err(AuthenticationError::Rejected(_)),
        ));
    }
}

#[test]
fn healthy_database_still_rejects_inactive_or_missing_credentials() {
    for (credential, sql) in [
        (None, ""),
        (Some("invalid"), ""),
        (
            Some("storage-error-session"),
            "UPDATE auth_sessions SET expires_at = '2000-01-01T00:00:00Z'",
        ),
        (
            Some("storage-error-session"),
            "UPDATE auth_sessions SET last_seen_at = '2000-01-01T00:00:00Z'",
        ),
        (
            Some("storage-error-session"),
            "UPDATE auth_sessions SET revoked_at = '2000-01-01T00:00:00Z'",
        ),
        (
            Some("storage-error-session"),
            "UPDATE auth_users SET disabled_at = '2000-01-01T00:00:00Z'",
        ),
    ] {
        let (_home, host) = tests::control_token_test_host();
        issue_session(&host);
        host.runtime_db()
            .transaction(|tx| Ok(tx.execute_batch(sql)?))
            .unwrap();
        let state = AppState::for_tcp(host);
        let headers = credential.map(session_headers).unwrap_or_default();
        let error = authenticate_session(&headers, &state).unwrap_err();
        assert!(matches!(error, AuthenticationError::Rejected(_)));
        let (status, Json(body)) = authentication_error_response(error);
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "auth_required");
    }
}

#[test]
fn infrastructure_mapper_keeps_quarantine_distinct_from_retryable_busy() {
    let source = crate::runtime_db::RuntimeDbProtectionError::new(
        std::path::Path::new("runtime.sqlite"),
        "deleted-open sidecar",
    );
    let (status, Json(body)) =
        authentication_error_response(AuthenticationError::Infrastructure(source.into()));
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "runtime_db_quarantined");
    assert_eq!(body["retryable"], false);
    assert_eq!(body["context"]["protection_state"], "quarantined");
}

#[tokio::test]
async fn oidc_static_token_is_not_session_admission_and_rejection_still_redirects() {
    let (_home, host, _) = tests::oidc_test_host_with_session();
    let mut config = (*host.config()).clone();
    config.control_token = Some("oidc-static-token".into());
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("done")),
    )
    .unwrap();
    let state = AppState::for_tcp(host);
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer oidc-static-token"),
    );
    assert!(matches!(
        authorize_control(&headers, &state),
        Err(AuthenticationError::Rejected(_))
    ));
    let app = router(state);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/status")
                .header(AUTHORIZATION, "Bearer oidc-static-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/")
                .header(ACCEPT, "text/html")
                .header(COOKIE, "holon_session=invalid")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(response.headers()[LOCATION], "/login");
}
