use super::*;
use axum::response::IntoResponse;
use axum::{routing::get, Router};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const V1_MANIFEST: &str = include_str!("../../../../../connectors/billing/1.0.0/connector.yaml");
const V1_SCHEMA: &str = include_str!("../../../../../connectors/billing/1.0.0/openapi.yaml");
const V1_README: &str = include_str!("../../../../../connectors/billing/1.0.0/README.md");
const V2_MANIFEST: &str = include_str!("../../../../../connectors/billing/2.0.0/connector.yaml");
const V2_SCHEMA: &str = include_str!("../../../../../connectors/billing/2.0.0/openapi.yaml");
const V2_README: &str = include_str!("../../../../../connectors/billing/2.0.0/README.md");

fn billing_files() -> Vec<(&'static str, Vec<u8>)> {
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

fn version_entry(version: &str, files: &[(&str, Vec<u8>)]) -> Value {
    json!({
        "version": version,
        "protocol": "openapi3",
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
            "versions": [
                version_entry("1.0.0", &v1),
                version_entry("2.0.0", &v2),
            ],
        }],
    })
}

/// Serve a fixture catalog; returns the origin URL and a request counter.
async fn serve_catalog(
    index: Value,
    files: Vec<(&'static str, Vec<u8>)>,
) -> (String, Arc<AtomicUsize>) {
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
        get(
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
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), counter)
}

async fn install_billing_v1(home: &Path, origin: &str) -> PackageLock {
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, origin).await.unwrap();
    let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
    let (outcome, lock) = install_version(
        &http,
        home,
        origin,
        ConnectorPackageSource::Official,
        connector,
        entry,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, InstallOutcome::Installed));
    lock
}

#[tokio::test]
async fn install_verifies_and_locks_the_package() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
    let lock = install_billing_v1(home.path(), &origin).await;
    assert_eq!(lock.id, "billing");
    assert_eq!(lock.version, "1.0.0");
    assert_eq!(lock.base_url, "https://api.billing.example.com");
    assert_eq!(lock.auth_type, "bearer");
    assert_eq!(lock.files.len(), 3);
    let dir = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    );
    assert!(dir.join("connector.yaml").exists());
    assert!(dir.join("openapi.yaml").exists());
    assert!(dir.join(PACKAGE_LOCK_FILE).exists());
    // Listing works from the local store with no origin.
    let packages = list_installed(home.path()).unwrap();
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0].id, "billing");
    assert_eq!(packages[0].version, "1.0.0");
    assert!(packages[0].lock_error.is_none());
}

#[tokio::test]
async fn install_is_idempotent_for_the_same_digests() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
    let (outcome, _) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        connector,
        entry,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, InstallOutcome::AlreadyPresent));

    let schema = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .join("openapi.yaml");
    std::fs::remove_file(&schema).unwrap();
    let error = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        connector,
        entry,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("openapi.yaml"), "{error}");
    assert!(!schema.exists(), "must not repair an immutable version");
}

#[tokio::test]
async fn a_known_same_version_with_a_different_digest_is_rejected() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    // The catalog now claims different content for the same version.
    let mut tampered = billing_files();
    tampered[1].1[0] ^= 0x01;
    let index = {
        let files = billing_files();
        let v1: Vec<(&str, Vec<u8>)> = files[..3].to_vec();
        let v2: Vec<(&str, Vec<u8>)> = files[3..].to_vec();
        let mut index = billing_index();
        let versions = index["connectors"][0]["versions"].as_array_mut().unwrap();
        versions[0] = version_entry("1.0.0", &tampered[..3].to_vec());
        let _ = (v1, v2);
        index
    };
    let (tampered_origin, _counter) = serve_catalog(index, tampered).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &tampered_origin).await.unwrap();
    let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
    let error = install_version(
        &http,
        home.path(),
        &tampered_origin,
        ConnectorPackageSource::Official,
        connector,
        entry,
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("different content"),
        "unexpected error: {error}"
    );
    // The installed package still verifies.
    load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .unwrap();
}

#[test]
fn catalog_rejects_malformed_or_unsupported_auth_without_echoing_it() {
    for auth in [
        json!({"type":"unknown"}),
        json!({"type":"basic","password":"fixture-private"}),
        json!({"type":"headers","fields":[],"headers":[]}),
        json!({"type":"headers","fields":[{"name":"key","sensitive":true}],
            "headers":[{"name":"Host","template":"{{key}}"}]}),
    ] {
        let mut index = billing_index();
        index["connectors"][0]["versions"][0]["auth"] = auth;
        let error =
            parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&index).unwrap())
                .unwrap_err();
        assert!(!format!("{error:#}").contains("fixture-private"));
    }
}

#[tokio::test]
async fn verified_manifest_must_match_index_and_local_lock() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _) = serve_catalog(billing_index(), billing_files()).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
    let mut changed = entry.clone();
    changed.auth = HttpConnectorAuth::Basic {};
    let source = ConnectorPackageSource::Official;
    assert!(
        install_version(&http, home.path(), &origin, source, connector, &changed)
            .await
            .is_err()
    );
    let dir = package_dir(home.path(), source, "billing", "1.0.0");
    assert!(!dir.exists());
    let mut lock = install_billing_v1(home.path(), &origin).await;
    lock.auth_type = "none".into();
    lock.auth = None;
    std::fs::write(lock_path(&dir), serde_json::to_vec(&lock).unwrap()).unwrap();
    assert!(load_package(home.path(), source, "billing", "1.0.0").is_err());
}

#[test]
fn compatibility_rejects_unknown_protocol_auth_and_capabilities() {
    let entry = CatalogVersionEntry {
        version: "1.0.0".into(),
        protocol: "grpc".into(),
        base_url: "https://api.billing.example.com".into(),
        auth: HttpConnectorAuth::Basic {},
        capabilities: vec!["http".into(), "grpc".into()],
        files: vec![],
        operations: vec![],
    };
    let error = entry.check_compatibility().unwrap_err();
    let message = error.to_string();
    assert!(message.contains("protocol"));
    let entry = CatalogVersionEntry {
        protocol: "openapi3".into(),
        auth: HttpConnectorAuth::Headers {
            fields: vec![],
            headers: vec![],
        },
        capabilities: vec!["http".into()],
        ..entry.clone()
    };
    assert!(entry
        .check_compatibility()
        .unwrap_err()
        .to_string()
        .contains("auth"));
    let entry = CatalogVersionEntry {
        auth: HttpConnectorAuth::None {},
        capabilities: vec!["http".into(), "websocket".into()],
        ..entry
    };
    assert!(entry
        .check_compatibility()
        .unwrap_err()
        .to_string()
        .contains("capabilities"));
}

#[tokio::test]
async fn corrupted_local_copies_fail_closed_without_origin_requests() {
    let home = tempfile::tempdir().unwrap();
    let (origin, counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    // Corrupt one stored byte.
    let schema_path = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .join("openapi.yaml");
    let mut bytes = std::fs::read(&schema_path).unwrap();
    bytes[10] ^= 0x01;
    std::fs::write(&schema_path, bytes).unwrap();
    let error = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("corrupted"), "unexpected error: {message}");
    assert!(message.contains("no catalog fallback"));
    // Loading a package is a pure local read: the origin server stayed
    // idle even though it is up.
    let requests_after_install = counter.load(Ordering::SeqCst);
    load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .unwrap_err();
    assert_eq!(counter.load(Ordering::SeqCst), requests_after_install);
}

#[tokio::test]
async fn extra_undeclared_files_fail_the_file_set_check() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    let dir = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    );
    std::fs::write(dir.join("stray.txt"), b"undeclared").unwrap();
    let error = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .unwrap_err();
    assert!(error.to_string().contains("file set"));
}

#[tokio::test]
async fn package_documents_and_operations_load_offline() {
    let home = tempfile::tempdir().unwrap();
    let (origin, counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    let requests_before = counter.load(Ordering::SeqCst);
    let (package, document, operations) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .await
    .unwrap();
    assert_eq!(package.lock.version, "1.0.0");
    assert_eq!(document["info"]["title"], "Billing API");
    assert_eq!(operations.keys().collect::<Vec<_>>(), vec!["listInvoices"]);
    // Zero origin requests for the offline load.
    assert_eq!(counter.load(Ordering::SeqCst), requests_before);
}

#[tokio::test]
async fn switch_diff_covers_target_auth_operations_and_bindings() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (connector, entry, _) = index.version("billing", Some("2.0.0")).unwrap();
    let staged = stage_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        connector,
        entry,
    )
    .await
    .unwrap();
    let target = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "2.0.0",
    );
    assert_eq!(staged.staging.path().parent(), target.parent());
    assert_eq!(list_installed(home.path()).unwrap().len(), 1);
    let (_current, _document, current_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .await
    .unwrap();
    let bindings = vec![ConnectorBindingConfigFile {
        agent_id: "agent-1".into(),
        connector_id: "billing".into(),
        tools: vec!["*".into()],
        events: vec![],
    }];
    let diff = compute_switch_diff(
        "billing",
        &staged.lock,
        &staged.operations,
        &staged.lock,
        &staged.operations,
        &bindings,
    );
    // Self-diff: nothing added, nothing removed.
    assert!(diff.operations_added.is_empty());
    // Real diff against v1:
    let current_lock = {
        let (package, _, _) = inspect_installed(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .await
        .unwrap();
        package.lock
    };
    let diff = compute_switch_diff(
        "billing",
        &current_lock,
        &current_ops,
        &staged.lock,
        &staged.operations,
        &bindings,
    );
    assert_eq!(
        diff.target_change.unwrap().to,
        "https://api.billing-v2.example.com"
    );
    assert!(diff.auth_change.is_none());
    assert_eq!(diff.operations_added.len(), 1);
    assert_eq!(diff.operations_added[0].method, "POST");
    assert_eq!(diff.operations_added[0].path, "/invoices");
    assert_eq!(
        diff.newly_covered_operations,
        vec!["createInvoice".to_owned()]
    );
    assert_eq!(diff.bindings.len(), 1);
    assert!(diff.bindings[0].wildcard);
}
