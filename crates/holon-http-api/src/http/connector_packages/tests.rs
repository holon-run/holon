use super::*;
use crate::config::{load_persisted_config_at, AppConfig, ControlAuthMode};
use crate::host::RuntimeHost;
use crate::http::router;
use crate::provider::StubProvider;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    response::IntoResponse,
    Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tempfile::tempdir;
use tokio::sync::{Mutex, MutexGuard};
use tower::ServiceExt;

const V1_MANIFEST: &str = include_str!("../../../../../connectors/billing/1.0.0/connector.yaml");
const V1_SCHEMA: &str = include_str!("../../../../../connectors/billing/1.0.0/openapi.yaml");
const V1_README: &str = include_str!("../../../../../connectors/billing/1.0.0/README.md");
const V2_MANIFEST: &str = include_str!("../../../../../connectors/billing/2.0.0/connector.yaml");
const V2_SCHEMA: &str = include_str!("../../../../../connectors/billing/2.0.0/openapi.yaml");
const V2_README: &str = include_str!("../../../../../connectors/billing/2.0.0/README.md");

static ORIGIN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub(super) async fn lock_origin() -> MutexGuard<'static, ()> {
    ORIGIN_LOCK.get_or_init(|| Mutex::new(())).lock().await
}

/// Sets the test catalog origin override and restores the previous value.
pub(super) struct OriginGuard {
    previous: Option<String>,
}

impl OriginGuard {
    pub(super) fn new(origin: &str) -> Self {
        let previous = std::env::var("HOLON_CONNECTOR_CATALOG_ORIGIN").ok();
        std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", origin);
        Self { previous }
    }

    pub(super) fn update(&self, origin: &str) {
        std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", origin);
    }
}

impl Drop for OriginGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", value),
            None => std::env::remove_var("HOLON_CONNECTOR_CATALOG_ORIGIN"),
        }
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn billing_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "billing/1.0.0/connector.yaml",
            V1_MANIFEST.as_bytes().to_vec(),
        ),
        ("billing/1.0.0/openapi.yaml", V1_SCHEMA.as_bytes().to_vec()),
        ("billing/1.0.0/README.md", V1_README.as_bytes().to_vec()),
        (
            "billing/2.0.0/connector.yaml",
            V2_MANIFEST.as_bytes().to_vec(),
        ),
        ("billing/2.0.0/openapi.yaml", V2_SCHEMA.as_bytes().to_vec()),
        ("billing/2.0.0/README.md", V2_README.as_bytes().to_vec()),
    ]
}

pub(super) fn version_entry(version: &str, files: &[(&str, Vec<u8>)]) -> Value {
    json!({
        "version": version,
        "baseUrl": if version == "1.0.0" {
            "https://api.billing.example.com"
        } else {
            "https://api.billing-v2.example.com"
        },
        "auth": {"type": "bearer"},
        "requires": {"capabilities": ["http", "openapi3"]},
        "description": "README.md",
        "files": files.iter().map(|(path, bytes)| json!({
            "path": path, "bytes": bytes.len(), "sha256": sha256_hex(bytes),
        })).collect::<Vec<_>>(),
        "operations": if version == "1.0.0" {
            json!([{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}])
        } else {
            json!([
                {"method": "GET", "path": "/invoices", "operationId": "listInvoices"},
                {"method": "POST", "path": "/invoices", "operationId": "createInvoice"},
            ])
        },
    })
}

fn billing_index() -> Value {
    let files = billing_files();
    let v1: Vec<(&str, Vec<u8>)> = files[..3].to_vec();
    let v2: Vec<(&str, Vec<u8>)> = files[3..].to_vec();
    json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [{
            "id": "billing",
            "name": "Billing",
            "summary": "Example billing service.",
            "protocol": "openapi3",
            "versions": [
                version_entry("1.0.0", &v1),
                version_entry("2.0.0", &v2),
            ],
        }],
    })
}

/// Serve a fixture catalog; returns origin URL, request counter, and task handle.
pub(super) async fn serve_catalog(
    index: Value,
    files: Vec<(&'static str, Vec<u8>)>,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let served: HashMap<String, Arc<Vec<u8>>> = files
        .into_iter()
        .map(|(path, bytes)| (format!("/connectors/{path}"), Arc::new(bytes)))
        .collect();
    let served = Arc::new(served);
    let counter_for_router = counter.clone();
    let index_json = Arc::new(index);
    let app = Router::new().route(
        "/connectors/{*path}",
        axum::routing::get(
            move |axum::extract::Path(path): axum::extract::Path<String>| async move {
                counter_for_router.fetch_add(1, Ordering::SeqCst);
                let path = format!("/connectors/{path}");
                if path == "/connectors/index.json" {
                    return axum::Json((*index_json).clone()).into_response();
                }
                match served.get(&path) {
                    Some(bytes) => axum::http::Response::builder()
                        .status(200)
                        .body(axum::body::Body::from((**bytes).clone()))
                        .unwrap(),
                    None => axum::http::Response::builder()
                        .status(404)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), counter, handle)
}

pub(super) fn test_state(home: &std::path::Path) -> AppState {
    // A restart must observe the persisted connector configuration, so
    // the minimal seed is only written for a fresh home.
    let config_path = home.join("config.json");
    if !config_path.exists() {
        fs::write(&config_path, r#"{"model":{"default":"openai/gpt-5.4"}}"#).unwrap();
    }
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf())).unwrap();
    config.control_token = None;
    config.control_auth_mode = ControlAuthMode::Auto;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    AppState::for_unix(host)
}

pub(super) async fn request_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let response = app
        .clone()
        .oneshot(
            builder
                .body(Body::from(body.unwrap_or_default().to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

async fn install_billing(app: &Router, version: &str) {
    let body = json!({"id": "billing", "version": version}).to_string();
    let (status, response) = request_json(
        app,
        "POST",
        "/api/control/connector-packages/install",
        Some(&body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["id"], "billing");
    assert_eq!(response["version"], version);
}

async fn put_profile(app: &Router, profile: &str) {
    let (status, response) = request_json(
        app,
        "PUT",
        &format!("/api/control/runtime/credentials/{profile}"),
        Some(r#"{"kind":"bearer_token","material":"test-token-value"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

async fn put_package_definition(
    app: &Router,
    connector_id: &str,
    version: &str,
    profile: Option<&str>,
) {
    let mut body = json!({
        "enabled": true,
        "transport": "package",
        "source": "official",
        "id": "billing",
        "version": version,
    });
    if let Some(profile) = profile {
        body["credential_profile"] = json!(profile);
    }
    let (status, response) = request_json(
        app,
        "PUT",
        &format!("/api/control/connectors/{connector_id}"),
        Some(&body.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

async fn bind(app: &Router, agent: &str) {
    bind_tools(app, agent, &["*"]).await;
}

async fn bind_tools(app: &Router, agent: &str, tools: &[&str]) {
    let body = json!({ "tools": tools, "events": [] }).to_string();
    let (status, response) = request_json(
        app,
        "PUT",
        &format!("/api/control/agents/{agent}/connectors/billing/binding"),
        Some(&body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

async fn unbind(app: &Router, agent: &str) {
    let (status, response) = request_json(
        app,
        "DELETE",
        &format!("/api/control/agents/{agent}/connectors/billing/binding"),
        Some(r#"{"tools":[],"events":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

async fn sync_billing(app: &Router) -> bool {
    let (status, response) = request_json(
        app,
        "POST",
        "/api/control/connectors",
        Some(r#"{"connector_id":"billing"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response["instances"][0]["synced"] == json!(true)
}

async fn show_definition(app: &Router) -> Value {
    let (status, response) =
        request_json(app, "GET", "/api/control/connectors/billing", None).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response
}

#[tokio::test]
async fn install_configure_bind_loads_offline_after_restart_with_zero_origin_requests() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, counter, server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let app = router(state.clone());

    install_billing(&app, "1.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
    bind(&app, "agent-1").await;
    assert!(sync_billing(&app).await);
    let show = show_definition(&app).await;
    assert_eq!(show["instance"]["cached_tool_count"], 1);
    assert_eq!(show["instance"]["binding_count"], 1);
    let requests_after_setup = counter.load(Ordering::SeqCst);
    assert!(requests_after_setup > 0);

    // Stop the catalog origin, clear the regenerable cache, and restart.
    server.abort();
    let _ = server.await;
    holon_runtime::mcp::schema::remove_installation_cache(home.path(), "billing").unwrap();
    drop(app);
    drop(state);

    let app = router(test_state(home.path()));
    assert!(sync_billing(&app).await);
    let show = show_definition(&app).await;
    assert_eq!(show["instance"]["cached_tool_count"], 1);
    assert_eq!(show["instance"]["binding_count"], 1);
    assert_eq!(counter.load(Ordering::SeqCst), requests_after_setup);
}

#[tokio::test]
async fn corrupted_local_copy_reports_error_without_contacting_origin() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, counter, server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let app = router(state.clone());

    install_billing(&app, "1.0.0").await;
    install_billing(&app, "2.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "2.0.0", Some("billing-prod")).await;
    server.abort();
    let _ = server.await;

    let schema_path = holon_runtime::mcp::packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .join("openapi.yaml");
    let mut bytes = fs::read(&schema_path).unwrap();
    bytes[10] ^= 0x01;
    fs::write(&schema_path, bytes).unwrap();
    let requests_before = counter.load(Ordering::SeqCst);

    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/rollback",
        Some(r#"{"to":"1.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "package_unavailable");
    let message = body["error"].as_str().unwrap();
    assert!(message.contains("corrupted"), "unexpected error: {message}");
    assert!(message.contains("no catalog fallback"));
    assert_eq!(counter.load(Ordering::SeqCst), requests_before);

    // A corrupt target cannot be saved either. Corrupt the already
    // configured version separately to exercise runtime sync.
    let (status, _) = request_json(
        &app, "PUT", "/api/control/connectors/billing",
        Some(r#"{"transport":"package","source":"official","id":"billing","version":"1.0.0","credential_profile":"billing-prod"}"#),
    ).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    fs::copy(
        &schema_path,
        holon_runtime::mcp::packages::package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "2.0.0",
        )
        .join("openapi.yaml"),
    )
    .unwrap();
    assert!(!sync_billing(&app).await);
    assert_eq!(counter.load(Ordering::SeqCst), requests_before);
    let show = show_definition(&app).await;
    assert_eq!(show["definition"]["version"], "2.0.0");
}

#[tokio::test]
async fn package_credentials_are_checked_on_save_and_switch() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    install_billing(&app, "2.0.0").await;
    let config = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(config.connectors.instances.is_empty());
    assert!(config.connectors.bindings.is_empty());
    let path = crate::config::credential_store_path(home.path());
    assert!(!path.exists());
    let url = "/api/control/connectors/billing";
    let mut definition =
        json!({"transport":"package","source":"official","id":"billing","version":"1.0.0"});
    let (status, _) = request_json(&app, "PUT", url, Some(&definition.to_string())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
    // Hold the config transaction across a concurrent profile replacement.
    let config_path = home.path().join("config.json");
    let before = fs::read(&config_path).unwrap();
    let transaction = PersistedConfigTransaction::begin(&config_path).unwrap();
    definition["credential_profile"] = json!("billing-prod");
    definition["version"] = json!("2.0.0");
    let body = definition.to_string();
    let mut save = Box::pin(request_json(&app, "PUT", url, Some(&body)));
    let wait = std::time::Duration::from_millis(100);
    assert!(tokio::time::timeout(wait, &mut save).await.is_err());
    let guard = crate::config::CredentialStoreLock::acquire_blocking(&path, wait).unwrap();
    // A hand edit replaces the named profile with Basic material.
    let mut store: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    store["profiles"]["billing-prod"] =
        json!({"kind":"api_key","username":"fixture","password":"fixture"});
    fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
    drop(transaction);
    assert!(tokio::time::timeout(wait, &mut save).await.is_err());
    drop(guard);
    let (status, _) = save.await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(fs::read(config_path).unwrap(), before);
    let (status, plan) = request_json(
        &app,
        "POST",
        &format!("{url}/upgrade"),
        Some(r#"{"to":"2.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["confirmations_required"]["credential"], true);
    let upgrade =
        r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com"}"#;
    let (status, _) = request_json(&app, "POST", &format!("{url}/upgrade"), Some(upgrade)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(persisted_version(home.path()), "1.0.0");
    put_profile(&app, "billing-prod").await;
    let (status, body) = request_json(&app, "POST", &format!("{url}/upgrade"), Some(upgrade)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
    let (status, _) = request_json(
        &app,
        "POST",
        &format!("{url}/rollback"),
        Some(r#"{"to":"1.0.0","confirm":true,"confirm_target":"https://api.billing.example.com"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(persisted_version(home.path()), "2.0.0");
}

fn header_catalog(
    home: &std::path::Path,
    next_field: &str,
) -> (Value, Vec<(&'static str, Vec<u8>)>) {
    let mut files = billing_files();
    let mut index = billing_index();
    for (i, (version, name, profile, target)) in [
        ("1.0.0", "X-Key", "old", "https://api.billing.example.com"),
        (
            "2.0.0",
            "X-Changed",
            "new",
            "https://api.billing-v2.example.com",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let field = if i == 0 { "key" } else { next_field };
        let template = format!("{{{{{field}}}}}");
        let auth = json!({"type":"headers","fields":[{"name":field,"sensitive":true}],
            "headers":[{"name":name,"template":template}]});
        let range = &mut files[i * 3..i * 3 + 3];
        range[0].1 = json!({"formatVersion":1,"id":"billing","version":version,"baseUrl":target,
            "protocol":"openapi3","apiSchema":"openapi.yaml","auth":auth})
        .to_string()
        .into_bytes();
        let mut entry = version_entry(version, range);
        entry["auth"] = auth.clone();
        index["connectors"][0]["versions"][i] = entry;
        crate::config::write_credential_profile_at(
            &crate::config::credential_store_path(home),
            profile,
            serde_json::from_value(
                json!({"kind":"api_key","fields":{(field):"fixture-private"},
                "headers":{(name.to_ascii_lowercase()):template},
                "http_binding":{"target":target,"auth":auth}}),
            )
            .unwrap(),
        )
        .unwrap();
    }
    (index, files)
}

#[tokio::test]
async fn package_switch_requires_replacement_when_header_fields_change() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (index, files) = header_catalog(home.path(), "other");
    let (origin, _, _server) = serve_catalog(index, files).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    put_package_definition(&app, "billing", "1.0.0", Some("old")).await;
    let url = "/api/control/connectors/billing/upgrade";
    let mut request = json!({"to":"2.0.0"});
    let (status, plan) = request_json(&app, "POST", url, Some(&request.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["confirmations_required"]["credential"], true);
    assert!(!plan.to_string().contains("fixture-private"));
    request["confirm"] = json!(true);
    let (status, body) = request_json(&app, "POST", url, Some(&request.to_string())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(persisted_version(home.path()), "1.0.0");
    request["credential"] = json!("new");
    let (status, body) = request_json(&app, "POST", url, Some(&request.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(persisted_version(home.path()), "2.0.0");
}

#[tokio::test]
async fn package_public_header_change_needs_a_confirmed_switch_in_both_directions() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (mut index, mut files) = header_catalog(home.path(), "key");
    let mut manifest: Value = serde_json::from_slice(&files[0].1).unwrap();
    let auth = manifest["auth"].clone();
    for (i, version) in ["1.0.0", "2.0.0"].into_iter().enumerate() {
        manifest["version"] = json!(version);
        manifest["auth"]["headers"] =
            json!([auth["headers"][0],{"name":"X-Revision","template":version}]);
        let range = &mut files[i * 3..i * 3 + 3];
        range[0].1 = serde_json::to_vec(&manifest).unwrap();
        range[1].1 = V1_SCHEMA.as_bytes().to_vec();
        let mut entry = version_entry(version, range);
        entry["auth"] = auth.clone();
        entry["baseUrl"] = manifest["baseUrl"].clone();
        entry["operations"] = index["connectors"][0]["versions"][0]["operations"].clone();
        index["connectors"][0]["versions"][i] = entry;
    }
    let (origin, _, _server) = serve_catalog(index, files).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    put_package_definition(&app, "billing", "1.0.0", Some("old")).await;
    for (action, from, to) in [
        ("upgrade", "1.0.0", "2.0.0"),
        ("rollback", "2.0.0", "1.0.0"),
    ] {
        let url = format!("/api/control/connectors/billing/{action}");
        let mut request = json!({"to":to,"confirm":false});
        let (status, plan) = request_json(&app, "POST", &url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert_eq!(
            plan["auth_change"],
            json!({"from":"headers","to":"headers"})
        );
        assert_eq!(plan["from_http"]["headers"][1]["template"], from);
        assert_eq!(plan["to_http"]["headers"][1]["template"], to);
        assert_eq!(persisted_version(home.path()), from);
        request["confirm"] = json!(true);
        request["confirm_auth"] = json!("bearer");
        let (status, _) = request_json(&app, "POST", &url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(persisted_version(home.path()), from);
        request["confirm_auth"] = json!("headers");
        let (status, body) = request_json(&app, "POST", &url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(persisted_version(home.path()), to);
    }
}

#[tokio::test]
async fn package_header_switch_reuses_explicit_id_and_displays_both_mappings() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (index, files) = header_catalog(home.path(), "key");
    let (origin, _, _server) = serve_catalog(index, files).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    let url = "/api/control/connectors/billing";
    put_package_definition(&app, "billing", "1.0.0", Some("new")).await;
    for (action, version, target, old, new) in [
        (
            "upgrade",
            "2.0.0",
            "https://api.billing-v2.example.com",
            "X-Key",
            "X-Changed",
        ),
        (
            "rollback",
            "1.0.0",
            "https://api.billing.example.com",
            "X-Changed",
            "X-Key",
        ),
    ] {
        let url = format!("{url}/{action}");
        let mut request = json!({"to":version});
        let (status, plan) = request_json(&app, "POST", &url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert_eq!(plan["from_http"]["headers"][0]["name"], old);
        assert_eq!(
            plan["to_http"]["headers"][0],
            json!({"name":new,"template":"{{key}}"})
        );
        assert_eq!(plan["to_http"]["target"], target);
        assert_eq!(
            plan["auth_change"],
            json!({"from":"headers","to":"headers"})
        );
        for field in ["target", "auth", "credential"] {
            assert_eq!(plan["confirmations_required"][field], false);
        }
        assert!(!plan.to_string().contains("fixture-private"));
        request["confirm"] = json!(true);
        request["credential"] = json!("missing");
        let (status, body) = request_json(&app, "POST", &url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_ne!(persisted_version(home.path()), version);
        request.as_object_mut().unwrap().remove("credential");
        let (status, body) = request_json(&app, "POST", &url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.to_string().contains("fixture-private"));
        assert_eq!(persisted_version(home.path()), version);
    }
}

#[tokio::test]
async fn package_credentials_are_detached_only_on_confirmed_switch_to_none() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let mut index = billing_index();
    let mut files = billing_files();
    files[3].1 = V2_MANIFEST
        .replace("type: bearer", "type: none")
        .into_bytes();
    let mut entry = version_entry("2.0.0", &files[3..]);
    entry["auth"]["type"] = json!("none");
    index["connectors"][0]["versions"][1] = entry;
    let (origin, _, _server) = serve_catalog(index, files).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    install_billing(&app, "2.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
    let path = crate::config::credential_store_path(home.path());
    let original = fs::read(&path).unwrap();
    let url = "/api/control/connectors/billing/upgrade";
    let mut request = json!({"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","confirm_auth":"none","credential":"billing-prod"});
    let (status, _) = request_json(&app, "POST", url, Some(&request.to_string())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(persisted_version(home.path()), "1.0.0");
    request.as_object_mut().unwrap().remove("credential");
    let (status, body) = request_json(&app, "POST", url, Some(&request.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let config = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(config.connectors.instances["billing"]
        .credential_profile
        .is_none());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(sync_billing(&app).await);
    let (status, _) = request_json(&app, "PUT", "/api/control/connectors/billing",
        Some(r#"{"transport":"package","source":"official","id":"billing","version":"2.0.0","credential_profile":"billing-prod"}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

fn persisted_version(home: &std::path::Path) -> String {
    let config = load_persisted_config_at(&home.join("config.json")).unwrap();
    match &config
        .connectors
        .instances
        .get("billing")
        .unwrap()
        .transport
    {
        ConnectorTransportConfigFile::Package { version, .. } => version.clone(),
        other => panic!("expected package transport, got {other:?}"),
    }
}

fn tampered_billing_files() -> Vec<(&'static str, Vec<u8>)> {
    let mut files = billing_files();
    let index = files
        .iter()
        .position(|(path, _)| *path == "billing/2.0.0/openapi.yaml")
        .unwrap();
    files[index].1.extend_from_slice(b"\n# tampered\n");
    files
}

#[tokio::test]
async fn upgrade_requires_confirmations_rejects_tampered_download_and_rolls_back() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, _counter, server) = serve_catalog(billing_index(), billing_files()).await;
    let env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
    bind(&app, "agent-1").await;

    // Plan shows the diff and required confirmations without changing anything.
    let (status, plan) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(r#"{"to":"2.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["from_version"], "1.0.0");
    assert_eq!(plan["to_version"], "2.0.0");
    assert_eq!(
        plan["target_change"]["from"],
        "https://api.billing.example.com"
    );
    assert_eq!(
        plan["target_change"]["to"],
        "https://api.billing-v2.example.com"
    );
    assert!(plan["auth_change"].is_null());
    assert_eq!(plan["operations_added"].as_array().unwrap().len(), 1);
    assert_eq!(plan["operations_added"][0]["method"], "POST");
    assert_eq!(plan["operations_added"][0]["path"], "/invoices");
    assert_eq!(plan["newly_covered_operations"], json!(["createInvoice"]));
    assert_eq!(plan["bindings"][0]["wildcard"], true);
    assert_eq!(plan["confirmations_required"]["target"], false);
    assert_eq!(plan["confirmations_required"]["auth"], false);
    assert_eq!(plan["confirmations_required"]["credential"], false);
    assert_eq!(
        plan["confirmations_required"]["allow_operations"],
        json!(["createInvoice"])
    );
    assert_eq!(persisted_version(home.path()), "1.0.0");

    // Missing confirmations are rejected and leave the instance untouched.
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(r#"{"to":"2.0.0","confirm":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("allow_operations"));
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://wrong.example.com"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("confirm_target"));
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(
            r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("allow_operations"));
    assert_eq!(persisted_version(home.path()), "1.0.0");

    // A concurrent binding change invalidates the reviewed plan.
    unbind(&app, "agent-1").await;
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(
            r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","allow_operations":["createInvoice"]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("allow_operations"));
    assert_eq!(persisted_version(home.path()), "1.0.0");
    bind(&app, "agent-1").await;

    // A tampered download fails verification and commits nothing.
    server.abort();
    let _ = server.await;
    let (tampered_origin, _, tampered_server) =
        serve_catalog(billing_index(), tampered_billing_files()).await;
    env.update(&tampered_origin);
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(
            r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","allow_operations":["createInvoice"]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["code"], "catalog_unavailable");
    assert_eq!(persisted_version(home.path()), "1.0.0");
    let v2_dir = holon_runtime::mcp::packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "2.0.0",
    );
    assert!(!v2_dir.exists());
    tampered_server.abort();
    let _ = tampered_server.await;

    // Successful confirmed upgrade keeps the old version and the profile.
    let (good_origin, _, good_server) = serve_catalog(billing_index(), billing_files()).await;
    env.update(&good_origin);
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(
            r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","allow_operations":["createInvoice"]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["committed"], true);
    assert_eq!(body["from_version"], "1.0.0");
    assert_eq!(body["to_version"], "2.0.0");
    assert_eq!(persisted_version(home.path()), "2.0.0");
    let v1_dir = holon_runtime::mcp::packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    );
    assert!(v1_dir.exists() && v2_dir.exists());
    let show = show_definition(&app).await;
    assert_eq!(show["instance"]["credential_profile"], "billing-prod");

    // Rollback works from the local store with the origin stopped.
    good_server.abort();
    let _ = good_server.await;
    let (status, plan) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/rollback",
        Some(r#"{"to":"1.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["from_version"], "2.0.0");
    assert_eq!(plan["to_version"], "1.0.0");
    assert_eq!(
        plan["target_change"]["to"],
        "https://api.billing.example.com"
    );
    assert_eq!(plan["confirmations_required"]["target"], false);
    assert_eq!(
        plan["confirmations_required"]["allow_operations"],
        json!([])
    );
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/rollback",
        Some(r#"{"to":"1.0.0","confirm":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["committed"], true);
    assert_eq!(body["to_version"], "1.0.0");
    assert_eq!(persisted_version(home.path()), "1.0.0");
    assert!(v1_dir.exists() && v2_dir.exists());
    let show = show_definition(&app).await;
    assert_eq!(show["instance"]["credential_profile"], "billing-prod");
}

#[tokio::test]
async fn upgrade_with_exact_openapi_tool_grants_tracks_retention_and_allow_operations() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, _counter, server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
    bind_tools(&app, "agent-1", &["get:/invoices"]).await;

    // Under canonical connector-wide access, any bound agent projects as wildcard
    // coverage in upgrade diffs, so newly added `createInvoice` requires explicit
    // `--allow-operation` confirmation.
    let (status, plan) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(r#"{"to":"2.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["grants_becoming_inert"], json!([]));
    assert_eq!(plan["newly_covered_operations"], json!(["createInvoice"]));
    assert_eq!(
        plan["confirmations_required"]["allow_operations"],
        json!(["createInvoice"])
    );
    assert_eq!(plan["bindings"][0]["wildcard"], true);
    assert_eq!(plan["bindings"][0]["tools"], json!(["*"]));

    // Repeating bind with deprecated tool flags keeps canonical connector-wide access.
    bind_tools(&app, "agent-1", &["post:/invoices"]).await;
    let (status, plan) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(r#"{"to":"2.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["grants_becoming_inert"], json!([]));
    assert_eq!(plan["newly_covered_operations"], json!(["createInvoice"]));
    assert_eq!(
        plan["confirmations_required"]["allow_operations"],
        json!(["createInvoice"])
    );

    // Omitting allow_operations is rejected; confirming with `createInvoice` succeeds.
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(
            r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("allow_operations"));
    assert_eq!(persisted_version(home.path()), "1.0.0");

    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(
            r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","allow_operations":["createInvoice"]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["committed"], true);
    assert_eq!(body["grants_becoming_inert"], json!([]));
    assert_eq!(body["newly_covered_operations"], json!(["createInvoice"]));
    assert_eq!(persisted_version(home.path()), "2.0.0");

    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn upgrade_rejects_an_installed_target_with_a_missing_schema() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    install_billing(&app, "2.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
    let schema = packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "2.0.0",
    )
    .join("openapi.yaml");
    fs::remove_file(&schema).unwrap();
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/upgrade",
        Some(r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "package_unavailable");
    assert!(body["error"].as_str().unwrap().contains("openapi.yaml"));
    assert_eq!(persisted_version(home.path()), "1.0.0");
    assert!(!schema.exists());
}

#[tokio::test]
async fn rollback_rechecks_its_target_after_a_concurrent_uninstall() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let gates = state.connector_catalog_gates.clone();
    let app = router(state);
    install_billing(&app, "1.0.0").await;
    install_billing(&app, "2.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "2.0.0", Some("billing-prod")).await;

    // Queue DELETE first on the FIFO gate. Each queued request owns
    // one Arc; rollback joins the queue only after reading v1.
    let gate = gates
        .lock(&package_gate_key(
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        ))
        .await;
    let wait_for_queue = |count: usize| {
        let mutex = tokio::sync::OwnedMutexGuard::mutex(&gate);
        tokio::time::timeout(std::time::Duration::from_secs(10), async move {
            while Arc::strong_count(mutex) < 1 + count {
                tokio::task::yield_now().await;
            }
        })
    };
    let delete_app = app.clone();
    let uninstall = tokio::spawn(async move {
        request_json(
            &delete_app,
            "DELETE",
            "/api/control/connector-packages/official/billing/1.0.0",
            Some("{}"),
        )
        .await
    });
    wait_for_queue(1).await.unwrap();
    let rollback = tokio::spawn(async move {
        request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/rollback",
            Some(r#"{"to":"1.0.0","confirm":true,"confirm_target":"https://api.billing.example.com"}"#),
        )
        .await
    });
    wait_for_queue(2).await.unwrap();
    drop(gate);
    let (status, body) = uninstall.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["removed"], true);
    let (status, body) = rollback.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "package_unavailable");
    assert_eq!(persisted_version(home.path()), "2.0.0");
}

#[test]
fn cancelling_delete_keeps_the_gate_until_removal_finishes() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(cancel_queued_delete());
}

async fn cancel_queued_delete() {
    // Park the only blocking worker after all previously queued tasks.
    async fn park_worker() -> std::sync::mpsc::Sender<()> {
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = wait.recv();
        });
        ready.await.unwrap();
        release
    }

    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let gates = state.connector_catalog_gates.clone();
    let app = router(state);
    install_billing(&app, "1.0.0").await;
    install_billing(&app, "2.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "2.0.0", Some("billing-prod")).await;

    let mut delete = Box::pin(request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/billing/1.0.0",
        Some("{}"),
    ));
    let check = park_worker().await;
    assert!(futures_util::poll!(&mut delete).is_pending());
    check.send(()).unwrap();
    // The reference check is done. Queue removal and cancel the request
    // before the worker can touch the filesystem.
    let remove = park_worker().await;
    assert!(futures_util::poll!(&mut delete).is_pending());
    drop(delete);
    let key = package_gate_key(ConnectorPackageSource::Official, "billing", "1.0.0");
    let mut acquire = Box::pin(gates.lock(&key));
    assert!(futures_util::poll!(&mut acquire).is_pending());
    remove.send(()).unwrap();
    drop(acquire.await);

    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connectors/billing/rollback",
        Some(r#"{"to":"1.0.0","confirm":true,"confirm_target":"https://api.billing.example.com"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "package_unavailable");
    assert_eq!(persisted_version(home.path()), "2.0.0");
}

#[tokio::test]
async fn uninstall_is_blocked_while_referenced_and_keeps_shared_profile() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let (origin, _counter, _server) = serve_catalog(billing_index(), billing_files()).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));
    install_billing(&app, "1.0.0").await;
    install_billing(&app, "2.0.0").await;
    put_profile(&app, "billing-prod").await;
    put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
    bind(&app, "agent-1").await;

    let v1_dir = holon_runtime::mcp::packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    );
    let v2_dir = holon_runtime::mcp::packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "2.0.0",
    );
    let (status, body) = request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/billing/1.0.0",
        Some("{}"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "package_in_use");
    assert!(body["error"].as_str().unwrap().contains("billing"));
    assert!(v1_dir.exists());

    // Unbinding alone is not enough: the instance still references the package.
    unbind(&app, "agent-1").await;
    let (status, _) = request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/billing/1.0.0",
        Some("{}"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = request_json(&app, "DELETE", "/api/control/connectors/billing", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/billing/1.0.0",
        Some("{}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["removed"], true);
    assert!(!v1_dir.exists());
    assert!(v2_dir.exists());

    // Shared credential profile is untouched by package removal.
    let (status, credentials) =
        request_json(&app, "GET", "/api/control/runtime/credentials", None).await;
    assert_eq!(status, StatusCode::OK);
    let profile = credentials["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["profile"] == "billing-prod")
        .expect("shared credential profile remains");
    assert_eq!(profile["configured"], true);
}

#[tokio::test]
async fn import_paste_accepts_documents_over_the_default_body_limit() {
    let home = tempdir().unwrap();
    let state = test_state(home.path());
    let app = router(state.clone());
    // A valid document padded past the framework's default 2 MiB body
    // limit with ignored YAML comments: the paste entrance must accept up
    // to the document cap like the file and URL entrances.
    let padding = "x".repeat(3 * 1024 * 1024);
    let padded = format!("{V1_SCHEMA}\n# padding {padding}\n");
    assert!(padded.len() > 2 * 1024 * 1024);
    let body = json!({
        "id": "billing-custom",
        "version": "1.0.0",
        "baseUrl": "https://api.billing.example.com",
        "authType": "bearer",
        "document": padded,
    })
    .to_string();
    let (status, value) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/import",
        Some(body.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["outcome"], "installed", "{value}");
}

#[tokio::test]
async fn catalog_exposes_and_serves_icon_png_without_index_key() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&128u32.to_be_bytes());
    png.extend_from_slice(&128u32.to_be_bytes());
    let mut files = billing_files();
    files.push(("icons/billing.png", png.clone()));
    let (origin, counter, server) = serve_catalog(billing_index(), files).await;
    let _env = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));

    let (status, catalog) =
        request_json(&app, "GET", "/api/control/connector-packages/catalog", None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert_eq!(
        catalog["connectors"][0]["icon_url"],
        "/control/connector-packages/catalog/billing/icon"
    );

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/control/connector-packages/catalog/billing/icon")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(
        response.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), png.as_slice());

    let (status, missing) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/catalog/absent/icon",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["code"], "connector_icon_not_found");

    let requests_before_invalid = counter.load(Ordering::SeqCst);
    for invalid in ["Bad_ID", "bad%2Fid", "..%2Fbilling"] {
        let (status, error) = request_json(
            &app,
            "GET",
            &format!("/api/control/connector-packages/catalog/{invalid}/icon"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {error}");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            requests_before_invalid,
            "{invalid}: invalid connector id must not reach the catalog origin"
        );
    }
    server.abort();
    let _ = server.await;
}
