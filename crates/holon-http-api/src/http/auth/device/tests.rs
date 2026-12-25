use super::*;

#[test]
fn device_store_approves_and_claims_exactly_once() {
    let now = Utc::now();
    let mut store = DeviceLoginStore::default();
    let started = store.start(Some("holon CLI (workstation)"), now).unwrap();

    // Only digests are stored, never raw codes.
    assert!(!store.transactions.contains_key(&started.device_code));
    assert!(!store.user_code_index.contains_key(&started.user_code));

    assert_eq!(
        store.poll(&started.device_code, now),
        DevicePollOutcome::Pending { interval: 5 }
    );

    // Polling faster than interval triggers slow_down with increased floor.
    assert_eq!(
        store.poll(&started.device_code, now + Duration::seconds(2)),
        DevicePollOutcome::SlowDown { interval: 10 }
    );

    // Lookup requires valid user code and returns confirmation token bound to browser session.
    let looked = store
        .lookup_for_browser(
            &started.user_code.to_lowercase(),
            "alice",
            "sess-a",
            now + Duration::seconds(3),
        )
        .unwrap();
    assert_eq!(looked.client_label, "holon CLI (workstation)");

    // Wrong confirmation token or different browser session cannot approve.
    assert_eq!(
        store.decide_for_browser(
            &started.user_code,
            "wrong-token",
            DeviceLoginDecision::Approve,
            "alice",
            "sess-a",
            now + Duration::seconds(4),
        ),
        Err(DeviceStoreError::InvalidOrExpired)
    );
    assert_eq!(
        store.decide_for_browser(
            &started.user_code,
            &looked.confirmation_token,
            DeviceLoginDecision::Approve,
            "bob",
            "sess-b",
            now + Duration::seconds(4),
        ),
        Err(DeviceStoreError::InvalidOrExpired)
    );

    // Legitimate browser session approves.
    assert_eq!(
        store
            .decide_for_browser(
                &started.user_code,
                &looked.confirmation_token,
                DeviceLoginDecision::Approve,
                "alice",
                "sess-a",
                now + Duration::seconds(5),
            )
            .unwrap(),
        "approved"
    );

    // Re-deciding or re-looking up the same user_code fails.
    assert_eq!(
        store.lookup_for_browser(
            &started.user_code,
            "alice",
            "sess-a",
            now + Duration::seconds(6)
        ),
        Err(DeviceStoreError::InvalidOrExpired)
    );

    // Poll after the slow_down interval claims once; replay fails.
    assert_eq!(
        store.poll(&started.device_code, now + Duration::seconds(13)),
        DevicePollOutcome::Claimed {
            user_id: "alice".to_string()
        }
    );
    assert_eq!(
        store.poll(&started.device_code, now + Duration::seconds(25)),
        DevicePollOutcome::Invalid
    );
}

#[test]
fn device_store_enforces_expiry_for_both_pending_and_approved_unclaimed() {
    let now = Utc::now();
    let policy = DeviceLoginPolicy {
        transaction_ttl: Duration::seconds(60),
        poll_interval: Duration::seconds(5),
        ..DeviceLoginPolicy::default()
    };
    let mut store = DeviceLoginStore::with_policy(policy);

    let pending_tx = store.start(None, now).unwrap();
    assert_eq!(
        store.poll(&pending_tx.device_code, now + Duration::seconds(60)),
        DevicePollOutcome::Expired
    );

    let approved_tx = store.start(None, now).unwrap();
    let looked = store
        .lookup_for_browser(
            &approved_tx.user_code,
            "alice",
            "sess-a",
            now + Duration::seconds(1),
        )
        .unwrap();
    store
        .decide_for_browser(
            &approved_tx.user_code,
            &looked.confirmation_token,
            DeviceLoginDecision::Approve,
            "alice",
            "sess-a",
            now + Duration::seconds(2),
        )
        .unwrap();
    // Approved but unclaimed past original expires_at must expire and not claim.
    assert_eq!(
        store.poll(&approved_tx.device_code, now + Duration::seconds(60)),
        DevicePollOutcome::Expired
    );
}

#[test]
fn device_store_handles_deny_cancel_and_rate_limits() {
    let now = Utc::now();
    let policy = DeviceLoginPolicy {
        max_active_transactions: 3,
        max_creations_per_window: 3,
        max_lookups_per_user_window: 3,
        ..DeviceLoginPolicy::default()
    };
    let mut store = DeviceLoginStore::with_policy(policy);

    let denied_tx = store.start(None, now).unwrap();
    let looked = store
        .lookup_for_browser(&denied_tx.user_code, "alice", "sess-a", now)
        .unwrap();
    assert_eq!(
        store
            .decide_for_browser(
                &denied_tx.user_code,
                &looked.confirmation_token,
                DeviceLoginDecision::Deny,
                "alice",
                "sess-a",
                now,
            )
            .unwrap(),
        "denied"
    );
    assert_eq!(
        store.poll(&denied_tx.device_code, now),
        DevicePollOutcome::Denied
    );

    let cancelled_tx = store.start(None, now).unwrap();
    assert!(store.cancel(&cancelled_tx.device_code, now));
    assert!(!store.cancel(&cancelled_tx.device_code, now));
    assert_eq!(
        store.poll(&cancelled_tx.device_code, now),
        DevicePollOutcome::Cancelled
    );

    let _third = store.start(None, now).unwrap();
    // 4th creation within window hits rate limit.
    assert!(matches!(
        store.start(None, now),
        Err(DeviceStoreError::RateLimited(_))
    ));

    // User lookup attempts hit rate limit after 3 attempts in window (alice already did 2 above).
    assert_eq!(
        store.lookup_for_browser("BBBB-CCCC", "alice", "sess-a", now),
        Err(DeviceStoreError::InvalidOrExpired)
    );
    assert!(matches!(
        store.lookup_for_browser("BBBB-CCCC", "alice", "sess-a", now),
        Err(DeviceStoreError::RateLimited(_))
    ));
}

fn oidc_device_test_host() -> (tempfile::TempDir, crate::host::RuntimeHost) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{
            "auth": {
                "mode": "oidc",
                "oidc": {
                    "issuer_url": "https://issuer.example",
                    "client_id": "holon-test",
                    "redirect_uri": "https://holon.example/api/auth/oidc/callback"
                }
            },
            "model": {"default": "openai/gpt-5.4"}
        }"#,
    )
    .unwrap();
    let config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let host = crate::host::RuntimeHost::new_with_provider(
        config,
        std::sync::Arc::new(crate::provider::StubProvider::new("done")),
    )
    .unwrap();
    (home, host)
}

fn local_test_host() -> (tempfile::TempDir, crate::host::RuntimeHost) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let host = crate::host::RuntimeHost::new_with_provider(
        config,
        std::sync::Arc::new(crate::provider::StubProvider::new("done")),
    )
    .unwrap();
    (home, host)
}

fn seed_oidc_web_session(host: &crate::host::RuntimeHost, user_id: &str) -> String {
    let now = Utc::now();
    host.runtime_db()
        .authentication()
        .upsert_user(&crate::authentication::AuthUserRecord {
            user_id: user_id.to_string(),
            issuer: "https://issuer.example".to_string(),
            subject: user_id.to_string(),
            display_name: Some("Alice Example".to_string()),
            email: Some("alice@example.com".to_string()),
            created_at: now,
            updated_at: now,
            disabled_at: None,
        })
        .unwrap();
    crate::oidc::issue_session(host.runtime_db(), &host.config().auth, user_id, "oidc", now)
        .unwrap()
        .credential
}

#[tokio::test]
async fn http_auth_method_and_device_endpoints_enforce_oidc_csrf_concurrency_and_restart() {
    use axum::body::to_bytes;
    use axum::http::header;
    use tower::ServiceExt;

    // 1. Local mode reports both capabilities false and rejects /api/auth/device/start.
    let (_local_home, local_host) = local_test_host();
    let local_app = router(AppState::for_tcp(local_host));
    let method_resp = local_app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/api/auth/method")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(method_resp.status(), StatusCode::OK);
    let method_json: Value =
        serde_json::from_slice(&to_bytes(method_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(method_json["mode"], "local");
    assert_eq!(method_json["native_oidc_loopback"], false);
    assert_eq!(method_json["device_login"], false);

    let local_start = local_app
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/start")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(local_start.status(), StatusCode::FORBIDDEN);

    // 2. OIDC mode advertises both capabilities true and redirects unauthenticated /device to /login?return_to=%2Fdevice.
    let (_oidc_home, host) = oidc_device_test_host();
    let state = AppState::for_tcp(host.clone());
    // Set poll_interval to 0s in test store so we can exercise immediate concurrent poll after approval.
    {
        let mut store = state.device_logins.lock().unwrap();
        *store = DeviceLoginStore::with_policy(DeviceLoginPolicy {
            poll_interval: Duration::seconds(0),
            ..DeviceLoginPolicy::default()
        });
    }
    let app = router(state.clone());

    let oidc_method = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/api/auth/method")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let oidc_method_json: Value =
        serde_json::from_slice(&to_bytes(oidc_method.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(oidc_method_json["mode"], "oidc");
    assert_eq!(oidc_method_json["native_oidc_loopback"], true);
    assert_eq!(oidc_method_json["device_login"], true);

    let unauth_device_page = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/device")
                .header(header::ACCEPT, "text/html")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_device_page.status(), StatusCode::FOUND);
    assert_eq!(
        unauth_device_page.headers()[header::LOCATION],
        "/login?return_to=%2Fdevice"
    );

    // 3. Start a device authorization transaction.
    let start_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/start")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"client_name":"test CLI"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    let started: Value =
        serde_json::from_slice(&to_bytes(start_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(started["verification_uri"], "https://holon.example/device");
    let user_code = started["user_code"].as_str().unwrap().to_string();
    let device_code = started["device_code"].as_str().unwrap().to_string();

    // Visiting /device with a valid OIDC cookie renders page and NEVER auto-approves.
    let browser_cred = seed_oidc_web_session(&host, "oidc-alice");
    let auth_device_page = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/device")
                .header(header::ACCEPT, "text/html")
                .header(header::COOKIE, format!("holon_session={browser_cred}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth_device_page.status(), StatusCode::OK);

    // Still pending after page visit.
    let poll_pending = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({"device_code": device_code}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(poll_pending.status(), StatusCode::OK);
    let poll_pending_json: Value = serde_json::from_slice(
        &to_bytes(poll_pending.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(poll_pending_json["status"], "pending");

    // 4. Reject unauthenticated, Bearer-only, cross-site Origin, Sec-Fetch-Site: cross-site, and missing Origin on lookup.
    for (desc, req) in [
        (
            "unauthenticated",
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/lookup")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "https://holon.example")
                .body(axum::body::Body::from(
                    json!({"user_code": user_code}).to_string(),
                ))
                .unwrap(),
        ),
        (
            "bearer_instead_of_cookie",
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/lookup")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "https://holon.example")
                .header(header::AUTHORIZATION, format!("Bearer {browser_cred}"))
                .body(axum::body::Body::from(
                    json!({"user_code": user_code}).to_string(),
                ))
                .unwrap(),
        ),
        (
            "cross_site_origin_even_with_empty_trusted_origins",
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/lookup")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::COOKIE, format!("holon_session={browser_cred}"))
                .body(axum::body::Body::from(
                    json!({"user_code": user_code}).to_string(),
                ))
                .unwrap(),
        ),
        (
            "cross_site_sec_fetch",
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/lookup")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "https://holon.example")
                .header("sec-fetch-site", "cross-site")
                .header(header::COOKIE, format!("holon_session={browser_cred}"))
                .body(axum::body::Body::from(
                    json!({"user_code": user_code}).to_string(),
                ))
                .unwrap(),
        ),
        (
            "missing_origin_and_sec_fetch",
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/lookup")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, format!("holon_session={browser_cred}"))
                .body(axum::body::Body::from(
                    json!({"user_code": user_code}).to_string(),
                ))
                .unwrap(),
        ),
    ] {
        let resp = app.clone().oneshot(req).await.unwrap();
        assert!(
            matches!(
                resp.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ),
            "case {desc} should be rejected with 401/403, got {}",
            resp.status()
        );
    }

    // 5. Legitimate same-origin OIDC browser lookup + approve.
    let lookup_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/lookup")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "https://holon.example")
                .header(header::COOKIE, format!("holon_session={browser_cred}"))
                .body(axum::body::Body::from(
                    json!({"user_code": user_code}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lookup_resp.status(), StatusCode::OK);
    let lookup_json: Value =
        serde_json::from_slice(&to_bytes(lookup_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(lookup_json["user_id"], "oidc-alice");
    assert!(lookup_json.get("device_code").is_none());
    let confirmation_token = lookup_json["confirmation_token"]
        .as_str()
        .unwrap()
        .to_string();

    let approve_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/decision")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, "https://holon.example")
                .header(header::COOKIE, format!("holon_session={browser_cred}"))
                .body(axum::body::Body::from(
                    json!({
                        "user_code": user_code,
                        "confirmation_token": confirmation_token,
                        "decision": "approve",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);
    let approve_json: Value = serde_json::from_slice(
        &to_bytes(approve_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(approve_json["status"], "approved");
    assert!(approve_json.get("credential").is_none());

    // 6. Concurrent poll has exactly ONE winner, and CLI session is independent of browser cookie!
    let make_poll = || {
        app.clone().oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({"device_code": device_code}).to_string(),
                ))
                .unwrap(),
        )
    };
    let (r1, r2) = tokio::join!(make_poll(), make_poll());
    let (r1, r2) = (r1.unwrap(), r2.unwrap());
    let mut statuses = vec![r1.status(), r2.status()];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, vec![StatusCode::OK, StatusCode::UNAUTHORIZED]);

    let winner_body = if r1.status() == StatusCode::OK {
        to_bytes(r1.into_body(), usize::MAX).await.unwrap()
    } else {
        to_bytes(r2.into_body(), usize::MAX).await.unwrap()
    };
    let cli_session: Value = serde_json::from_slice(&winner_body).unwrap();
    let cli_cred = cli_session["credential"].as_str().unwrap();
    assert_ne!(cli_cred, browser_cred);
    assert_eq!(cli_session["user_id"], "oidc-alice");

    // Verify CLI session works via /api/auth/session/me and survives browser logout.
    let logout_browser = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/session/logout")
                .header(header::COOKIE, format!("holon_session={browser_cred}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_browser.status(), StatusCode::NO_CONTENT);

    let me_cli = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/api/auth/session/me")
                .header(header::AUTHORIZATION, format!("Bearer {cli_cred}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me_cli.status(), StatusCode::OK);
    let me_cli_json: Value =
        serde_json::from_slice(&to_bytes(me_cli.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(me_cli_json["user_id"], "oidc-alice");
    assert_eq!(me_cli_json["auth_method"], "oidc_device");

    // 7. Simulated daemon restart (new AppState on same host) invalidates pending transactions.
    let start_before_restart = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/start")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let before_json: Value = serde_json::from_slice(
        &to_bytes(start_before_restart.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let restarted_app = router(AppState::for_tcp(host));
    let poll_after_restart = restarted_app
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({"device_code": before_json["device_code"]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(poll_after_restart.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn http_native_exchange_isolates_cli_tickets_from_mobile_and_generic_clients() {
    use axum::body::to_bytes;
    use axum::http::header;
    use tower::ServiceExt;

    let (_home, host) = oidc_device_test_host();
    let _ = seed_oidc_web_session(&host, "oidc-cli-user");
    let app = router(AppState::for_tcp(host.clone()));
    let now = Utc::now();

    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = crate::oidc::pkce_challenge(verifier);
    let cli_ticket = "1".repeat(64);
    let mobile_ticket = "2".repeat(64);
    let port: u16 = 44556;

    host.runtime_db()
        .authentication()
        .insert_bootstrap_credential(&crate::authentication::BootstrapCredentialRecord {
            credential_digest: crate::authentication::digest_secret(&cli_ticket),
            user_id: Some("oidc-cli-user".to_string()),
            scope: crate::oidc::cli_native_ticket_scope(port, &challenge),
            created_at: now,
            expires_at: now + Duration::minutes(2),
            consumed_at: None,
            revoked_at: None,
        })
        .unwrap();
    host.runtime_db()
        .authentication()
        .insert_bootstrap_credential(&crate::authentication::BootstrapCredentialRecord {
            credential_digest: crate::authentication::digest_secret(&mobile_ticket),
            user_id: Some("oidc-cli-user".to_string()),
            scope: format!("native-session:{challenge}"),
            created_at: now,
            expires_at: now + Duration::minutes(2),
            consumed_at: None,
            revoked_at: None,
        })
        .unwrap();

    let post_exchange = |path: &str, body: Value| {
        app.clone().oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
    };

    // CLI ticket rejected when missing client, client=android, wrong port, port=0, or browser exchange.
    for (path, payload) in [
        (
            "/api/auth/session/exchange/native",
            json!({"credential": cli_ticket, "native_verifier": verifier}),
        ),
        (
            "/api/auth/session/exchange/native",
            json!({"credential": cli_ticket, "native_verifier": verifier, "client": "android"}),
        ),
        (
            "/api/auth/session/exchange/native",
            json!({"credential": cli_ticket, "native_verifier": verifier, "client": "cli", "callback_port": port + 1}),
        ),
        (
            "/api/auth/session/exchange/native",
            json!({"credential": cli_ticket, "native_verifier": verifier, "client": "cli", "callback_port": 0}),
        ),
        (
            "/api/auth/session/exchange/native",
            json!({"credential": cli_ticket, "native_verifier": verifier, "client": "cli"}),
        ),
        (
            "/api/auth/session/exchange",
            json!({"credential": cli_ticket, "native_verifier": verifier, "client": "cli", "callback_port": port}),
        ),
        // CLI branch rejects mobile ticket
        (
            "/api/auth/session/exchange/native",
            json!({"credential": mobile_ticket, "native_verifier": verifier, "client": "cli", "callback_port": port}),
        ),
        // Mobile client cannot supply callback_port
        (
            "/api/auth/session/exchange/native",
            json!({"credential": mobile_ticket, "native_verifier": verifier, "client": "android", "callback_port": port}),
        ),
    ] {
        let resp = post_exchange(path, payload).await.unwrap();
        assert!(
            matches!(
                resp.status(),
                StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED
            ),
            "expected 400/401 for {path}, got {}",
            resp.status()
        );
    }

    // Exact CLI exchange succeeds once; replay fails.
    let cli_ok = post_exchange(
        "/api/auth/session/exchange/native",
        json!({"credential": cli_ticket, "native_verifier": verifier, "client": "cli", "callback_port": port}),
    )
    .await
    .unwrap();
    assert_eq!(cli_ok.status(), StatusCode::OK);
    let cli_ok_json: Value =
        serde_json::from_slice(&to_bytes(cli_ok.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(cli_ok_json["ok"], true);
    assert_eq!(cli_ok_json["user_id"], "oidc-cli-user");

    let cli_replay = post_exchange(
        "/api/auth/session/exchange/native",
        json!({"credential": cli_ticket, "native_verifier": verifier, "client": "cli", "callback_port": port}),
    )
    .await
    .unwrap();
    assert_eq!(cli_replay.status(), StatusCode::UNAUTHORIZED);

    // Existing mobile exchange still works without regression.
    let mobile_ok = post_exchange(
        "/api/auth/session/exchange/native",
        json!({"credential": mobile_ticket, "native_verifier": verifier}),
    )
    .await
    .unwrap();
    assert_eq!(mobile_ok.status(), StatusCode::OK);
}
