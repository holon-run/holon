use super::*;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::net::TcpListener;

#[test]
fn classify_rejects_cross_provider_mismatch_and_ignores_unknown_sources() {
    assert_eq!(
        classify_exclusive_push_source(Some("telegram-mcp"), "telegram.bot.updates"),
        Ok(Some(ExclusivePushSourceKind::Telegram))
    );
    assert_eq!(
        classify_exclusive_push_source(Some("feishu-mcp"), "feishu.chat.messages"),
        Ok(Some(ExclusivePushSourceKind::Feishu))
    );
    assert_eq!(
        classify_exclusive_push_source(Some("feishu-mcp"), "feishu.mentions"),
        Ok(Some(ExclusivePushSourceKind::Feishu))
    );
    // Untrusted/unknown provider is NEVER admitted into exclusive push even if
    // it advertises a matching event name string.
    assert_eq!(
        classify_exclusive_push_source(None, "telegram.bot.updates"),
        Ok(None)
    );
    assert_eq!(
        classify_exclusive_push_source(None, "feishu.mentions"),
        Ok(None)
    );
    // Unknown source is NEVER admitted into exclusive push.
    assert_eq!(
        classify_exclusive_push_source(Some("github-mcp"), "github.notifications"),
        Ok(None)
    );
    assert_eq!(
        classify_exclusive_push_source(None, "custom.unknown.events"),
        Ok(None)
    );
    // Cross-provider mismatches fail closed.
    assert!(matches!(
        classify_exclusive_push_source(Some("telegram-mcp"), "feishu.mentions"),
        Err(ExclusiveIdentityError::IdentityMismatch(_))
    ));
    assert!(matches!(
        classify_exclusive_push_source(Some("feishu-mcp"), "telegram.bot.updates"),
        Err(ExclusiveIdentityError::IdentityMismatch(_))
    ));
}

#[test]
fn api_base_normalization_matches_plugin_rules_and_rejects_unsafe_urls() {
    let (_, env) = parse_telegram_api_base("https://api.telegram.org/").unwrap();
    assert_eq!(env, "api.telegram.org");
    let (_, env_local) = parse_telegram_api_base("http://127.0.0.1:18080/custom/").unwrap();
    assert_eq!(env_local, "127.0.0.1:18080/custom");
    assert!(parse_telegram_api_base("https://user:pass@api.telegram.org").is_err());
    assert!(parse_telegram_api_base("https://api.telegram.org?foo=bar").is_err());

    let (origin, feishu_env) =
        parse_feishu_api_base("https://open.larksuite.com/open-apis").unwrap();
    assert_eq!(origin, "https://open.larksuite.com");
    assert_eq!(feishu_env, "open.larksuite.com");
    let (local_origin, local_env) =
        parse_feishu_api_base("http://127.0.0.1:19090/open-apis/").unwrap();
    assert_eq!(local_origin, "http://127.0.0.1:19090");
    assert_eq!(local_env, "127.0.0.1:19090");
    // Remote non-HTTPS HTTP base is rejected for Feishu.
    assert!(parse_feishu_api_base("http://open.feishu.cn/open-apis").is_err());
    assert!(parse_feishu_api_base("https://open.feishu.cn/other").is_err());
}

#[tokio::test]
async fn verify_telegram_identity_checks_get_me_matches_token_and_never_leaks_secret() {
    const SECRET_TOKEN: &str = "771234567:AAHsecretTokenNeverLeakValue1234567890";

    #[derive(Clone)]
    struct TgState {
        returned_id: u64,
        is_bot: bool,
        status: StatusCode,
        hits: Arc<AtomicUsize>,
    }

    async fn handle_get_me(State(st): State<TgState>) -> (StatusCode, Json<Value>) {
        st.hits.fetch_add(1, Ordering::SeqCst);
        (
            st.status,
            Json(json!({
                "ok": st.status.is_success(),
                "result": {
                    "id": st.returned_id,
                    "is_bot": st.is_bot,
                    "username": "verified_bot"
                }
            })),
        )
    }

    // 1. Valid getMe matching token prefix succeeds.
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(&format!("/bot{SECRET_TOKEN}/getMe"), post(handle_get_me))
        .with_state(TgState {
            returned_id: 771234567,
            is_bot: true,
            status: StatusCode::OK,
            hits: hits.clone(),
        });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let env = HashMap::from([
        ("TELEGRAM_BOT_TOKEN".to_owned(), SECRET_TOKEN.to_owned()),
        ("TELEGRAM_API_BASE".to_owned(), format!("http://{addr}")),
    ]);
    let verified = verify_exclusive_push_identity_from_env(
        ExclusivePushSourceKind::Telegram,
        &env,
        Some("rev-1".to_owned()),
    )
    .await
    .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(verified.principal_id, "771234567");
    assert_eq!(verified.principal_kind, "telegram_bot");
    assert_eq!(verified.trusted_provider_id, "telegram-mcp");
    assert!(!verified.exclusive_host_key.as_str().contains(SECRET_TOKEN));
    server.abort();

    // 2. Mismatched bot id from getMe MUST fail closed without leaking token.
    let app_mismatch = Router::new()
        .route(&format!("/bot{SECRET_TOKEN}/getMe"), post(handle_get_me))
        .with_state(TgState {
            returned_id: 999999999,
            is_bot: true,
            status: StatusCode::OK,
            hits: Arc::new(AtomicUsize::new(0)),
        });
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let server2 = tokio::spawn(async move {
        let _ = axum::serve(listener2, app_mismatch).await;
    });

    let env2 = HashMap::from([
        ("TELEGRAM_BOT_TOKEN".to_owned(), SECRET_TOKEN.to_owned()),
        ("TELEGRAM_API_BASE".to_owned(), format!("http://{addr2}")),
    ]);
    let err =
        verify_exclusive_push_identity_from_env(ExclusivePushSourceKind::Telegram, &env2, None)
            .await
            .unwrap_err();
    assert!(matches!(err, ExclusiveIdentityError::IdentityMismatch(_)));
    assert!(!err.to_string().contains(SECRET_TOKEN));
    server2.abort();
}

#[tokio::test]
async fn verify_feishu_identity_checks_app_credentials_and_rejects_tenant_token_only() {
    const APP_ID: &str = "cli_verify_test_app";
    const APP_SECRET: &str = "fs-secret-must-never-leak-987654";
    const TENANT_TOKEN: &str = "t-tenant-secret-must-never-leak";

    let app = Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|Json(body): Json<Value>| async move {
                if body.get("app_id").and_then(Value::as_str) == Some(APP_ID)
                    && body.get("app_secret").and_then(Value::as_str) == Some(APP_SECRET)
                {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "code": 0,
                            "tenant_access_token": TENANT_TOKEN,
                            "expire": 7200
                        })),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "code": 10014,
                            "msg": "invalid secret"
                        })),
                    )
                }
            }),
        )
        .route(
            "/open-apis/bot/v3/info",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == format!("Bearer {TENANT_TOKEN}") {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "code": 0,
                            "bot": { "open_id": "ou_verified_bot_001" }
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({ "code": 99991663, "msg": "invalid token" })),
                    )
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. Valid app_id + app_secret verifies cleanly.
    let env = HashMap::from([
        ("FEISHU_APP_ID".to_owned(), APP_ID.to_owned()),
        ("FEISHU_APP_SECRET".to_owned(), APP_SECRET.to_owned()),
        (
            "FEISHU_API_BASE".to_owned(),
            format!("http://{addr}/open-apis"),
        ),
    ]);
    let verified = verify_exclusive_push_identity_from_env(
        ExclusivePushSourceKind::Feishu,
        &env,
        Some("rev-fs-1".to_owned()),
    )
    .await
    .unwrap();
    assert_eq!(verified.principal_id, APP_ID);
    assert_eq!(verified.principal_kind, "feishu_app");
    assert_eq!(verified.trusted_provider_id, "feishu-mcp");
    assert!(!verified.exclusive_host_key.as_str().contains(APP_SECRET));
    assert!(!verified.exclusive_host_key.as_str().contains(TENANT_TOKEN));

    // 2. Bad app_secret fails with CredentialsUnavailable and never leaks secret.
    let bad_env = HashMap::from([
        ("FEISHU_APP_ID".to_owned(), APP_ID.to_owned()),
        (
            "FEISHU_APP_SECRET".to_owned(),
            "wrong-secret-xyz".to_owned(),
        ),
        (
            "FEISHU_API_BASE".to_owned(),
            format!("http://{addr}/open-apis"),
        ),
    ]);
    let err =
        verify_exclusive_push_identity_from_env(ExclusivePushSourceKind::Feishu, &bad_env, None)
            .await
            .unwrap_err();
    assert!(matches!(
        err,
        ExclusiveIdentityError::CredentialsUnavailable(_)
    ));
    assert!(!err.to_string().contains("wrong-secret-xyz"));

    // 3. Tools-only FEISHU_TENANT_ACCESS_TOKEN is rejected for live Push.
    let tenant_only = HashMap::from([
        (
            "FEISHU_TENANT_ACCESS_TOKEN".to_owned(),
            TENANT_TOKEN.to_owned(),
        ),
        (
            "FEISHU_API_BASE".to_owned(),
            format!("http://{addr}/open-apis"),
        ),
    ]);
    let err = verify_exclusive_push_identity_from_env(
        ExclusivePushSourceKind::Feishu,
        &tenant_only,
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        ExclusiveIdentityError::CredentialsUnavailable(_)
    ));
    assert!(!err.to_string().contains(TENANT_TOKEN));

    server.abort();
}

#[test]
fn parse_telegram_api_base_rejects_non_loopback_plaintext_http() {
    assert!(parse_telegram_api_base("https://api.telegram.org").is_ok());
    assert!(parse_telegram_api_base("http://127.0.0.1:8081").is_ok());
    assert!(parse_telegram_api_base("http://localhost:8081").is_ok());
    assert!(parse_telegram_api_base("http://[::1]:8081").is_ok());
    // Non-loopback plaintext HTTP would expose TELEGRAM_BOT_TOKEN in the URL path.
    assert!(matches!(
        parse_telegram_api_base("http://api.telegram.org"),
        Err(ExclusiveIdentityError::InvalidConfiguration(_))
    ));
    assert!(matches!(
        parse_telegram_api_base("http://10.0.0.5:8081"),
        Err(ExclusiveIdentityError::InvalidConfiguration(_))
    ));
}
