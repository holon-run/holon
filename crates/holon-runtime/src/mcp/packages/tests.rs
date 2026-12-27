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
async fn mixed_manifest_headers_are_locked_and_sent_once_only_to_checked_operations() -> Result<()>
{
    use axum::{http::HeaderMap, response::Redirect, Json};
    use std::fs;
    use tokio::net::TcpListener;

    let (home, host) = crate::runtime::http_test_support::test_host();
    let home = home.path();
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", socket.local_addr()?);
    let sink = TcpListener::bind("127.0.0.1:0").await?;
    let redirect = format!("http://{}/leak", sink.local_addr()?);
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let capture = get(move |uri: axum::http::Uri, headers: HeaderMap| async move {
        sent.send((uri, headers)).unwrap();
        Json(json!({"ok":true}))
    });
    let other = Router::new().route("/leak", capture.clone());
    let app = Router::new()
        .route(
            "/move",
            get(move || async move { Redirect::temporary(&redirect) }),
        )
        .fallback_service(capture);
    let server = tokio::spawn(async move { axum::serve(socket, app).await });
    let second = tokio::spawn(async move { axum::serve(sink, other).await });

    let dynamic = json!({"type":"headers","fields":[{"name":"notionKey","sensitive":true}],
        "headers":[{"name":"Authorization","template":"Bearer {{notionKey}}"}]});
    let mut auth = dynamic.clone();
    auth["headers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"Notion-Version","template":"2026-03-11"}));
    let mut files = billing_files();
    files[0].1 = serde_json::to_vec(&json!({"formatVersion":1,"id":"billing","version":"1.0.0",
        "protocol":"openapi3","baseUrl":endpoint,"apiSchema":"openapi.yaml","auth":auth}))?;
    let param = json!([{"name":"noTION-VERSION","in":"header","required":true,
        "schema":{"type":"string","default":"bad"}}]);
    let op = json!({"responses":{"200":{"description":"OK"}}});
    let mut conflict = op.clone();
    conflict["parameters"] = param.clone();
    let mut lookup = op.clone();
    lookup["parameters"] = json!([{"$ref":"#/components/parameters/Lookup"}]);
    files[1].1 = serde_json::to_vec(
        &json!({"openapi":"3.0.3","info":{"title":"Fixture","version":"1"},
        "components":{"parameters":{"Lookup":{"name":"authorization","in":"query",
            "required":true,"schema":{"type":"string"}}}},
        "servers":[{"url":endpoint}],"paths":{"/users/me":{"get":op},"/read":{"get":op},
        "/read/{notion-version}":{"parameters":[{"name":"notion-version","in":"path",
            "required":true,"schema":{"type":"string"}}],"get":lookup},
        "/path":{"parameters":param,"get":op},"/operation":{"get":conflict},"/move":{"get":op}}}),
    )?;
    let mut index = billing_index();
    let mut entry = version_entry("1.0.0", &files[..3]);
    entry["auth"] = dynamic;
    entry["baseUrl"] = json!(endpoint);
    entry["operations"] = json!([]);
    index["connectors"][0]["versions"][0] = entry;
    let (origin, count) = serve_catalog(index, files).await;
    let lock = install_billing_v1(home, &origin).await;
    assert_eq!(lock.http_auth().unwrap().headers[1].template, "2026-03-11");
    let before = count.load(Ordering::SeqCst);
    let store = holon_config::credential_store_path(home);
    holon_config::write_credential_profile_at(
        &store,
        "demo",
        serde_json::from_value(json!({"kind":"api_key","fields":{"notionKey":"fixture"}}))?,
    )?;
    assert!(!fs::read_to_string(&store)?.contains("2026-03-11"));
    let instance = serde_json::from_value(json!({"transport":"package","source":"official",
        "id":"billing","version":"1.0.0","credential_profile":"demo"}))?;
    let call = |tool, args| {
        crate::mcp::http_catalog::invoke(
            home,
            "demo",
            &instance,
            tool,
            args,
            host.inner.mcp_host.credential_lock.clone(),
        )
    };
    for (tool, args, expected) in [
        ("get:/users/me", json!({}), "/users/me"),
        ("get:/read", json!({}), "/read"),
        (
            "get:/read/{notion-version}",
            json!({"notion-version":"book","authorization":"lookup"}),
            "/read/book?authorization=lookup",
        ),
    ] {
        call(tool, args).await?;
        let (uri, actual) = requests.try_recv()?;
        assert_eq!(uri, expected);
        assert_eq!(actual.get_all("notion-version").iter().count(), 1);
        assert_eq!(actual["notion-version"], "2026-03-11");
        assert_eq!(actual.get_all("authorization").iter().count(), 1);
        assert_eq!(actual["authorization"], "Bearer fixture");
    }
    assert!(call("get:/read", json!({"NOTION-version":"bad"}))
        .await
        .is_err());
    assert!(call(
        "get:/read/{notion-version}",
        json!({"notion-version":"book","authorization":"lookup","Authorization":"bad"})
    )
    .await
    .is_err());
    for tool in ["get:/path", "get:/operation", "get:/move"] {
        assert!(call(tool, json!({})).await.is_err());
    }
    let dir = package_dir(home, ConnectorPackageSource::Official, "billing", "1.0.0");
    let manifest = dir.join("connector.yaml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)?.replace("2026-03-11", "2026-03-12"),
    )?;
    assert!(call("get:/read", json!({})).await.is_err());
    assert!(requests.try_recv().is_err());
    assert_eq!(count.load(Ordering::SeqCst), before);
    server.abort();
    second.abort();
    host.shutdown().await?;
    Ok(())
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
fn catalog_validates_optional_icon_and_defaults_to_canonical_path() {
    let mut index = billing_index();
    index["connectors"][0]["icon"] = json!("icons/billing.png");
    let parsed =
        parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&index).unwrap()).unwrap();
    assert_eq!(
        parsed
            .connectors
            .get("billing")
            .unwrap()
            .icon_path
            .as_deref(),
        Some("icons/billing.png")
    );
    let without_icon = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&billing_index()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        without_icon
            .connectors
            .get("billing")
            .unwrap()
            .icon_path
            .as_deref(),
        Some("icons/billing.png")
    );
    for bad in [
        "../icons/billing.png",
        "icons/other.png",
        "https://evil.example.com/billing.png",
    ] {
        let mut invalid = billing_index();
        invalid["connectors"][0]["icon"] = json!(bad);
        assert!(
            parse_catalog_index(
                DEFAULT_CATALOG_ORIGIN,
                &serde_json::to_vec(&invalid).unwrap()
            )
            .is_err(),
            "icon path {bad} must be rejected"
        );
    }
}

fn test_png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes
}

#[test]
fn validates_catalog_icon_png_shape_and_bounds() {
    let valid = test_png_header(128, 128);
    validate_catalog_icon_bytes(&valid).unwrap();
    assert!(validate_catalog_icon_bytes(&test_png_header(64, 64)).is_err());
    assert!(validate_catalog_icon_bytes(b"not a png").is_err());
    let mut oversized = valid;
    oversized.resize(MAX_CATALOG_ICON_BYTES as usize + 1, 0);
    assert!(validate_catalog_icon_bytes(&oversized).is_err());
}

#[tokio::test]
async fn fetches_catalog_icon_and_reports_missing_or_invalid_assets() {
    let http = catalog_http_client().unwrap();
    let png = test_png_header(128, 128);
    let (origin, counter) =
        serve_catalog(billing_index(), vec![("icons/billing.png", png.clone())]).await;
    assert_eq!(
        fetch_catalog_icon(&http, &origin, "billing", "icons/billing.png")
            .await
            .unwrap(),
        Some(png)
    );
    assert_eq!(
        fetch_catalog_icon(&http, &origin, "missing", "icons/missing.png")
            .await
            .unwrap(),
        None
    );
    let requests_before_invalid = counter.load(Ordering::SeqCst);
    for invalid in ["../billing", "billing/extra", "Bad_ID", "-billing"] {
        let error = fetch_catalog_icon(&http, &origin, invalid, &format!("icons/{invalid}.png"))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("invalid connector package id"),
            "{invalid}: {error}"
        );
        assert_eq!(
            counter.load(Ordering::SeqCst),
            requests_before_invalid,
            "{invalid}: invalid connector id must not reach the catalog origin"
        );
    }
    let (origin, _) = serve_catalog(
        billing_index(),
        vec![("icons/billing.png", b"invalid".to_vec())],
    )
    .await;
    assert!(
        fetch_catalog_icon(&http, &origin, "billing", "icons/billing.png")
            .await
            .is_err()
    );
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
    changed.auth = Some(HttpConnectorAuth::Basic {});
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
        api_schema: None,
        auth: Some(HttpConnectorAuth::Basic {}),
        capabilities: vec!["http".into(), "grpc".into()],
        files: vec![],
        operations: vec![],
        methods: vec![],
        mcp: None,
        remote_mcp: None,
    };
    let error = entry.check_compatibility().unwrap_err();
    let message = error.to_string();
    assert!(message.contains("protocol"), "{message}");
    let entry = CatalogVersionEntry {
        protocol: "openapi3".into(),
        auth: Some(HttpConnectorAuth::Headers {
            fields: vec![],
            headers: vec![],
        }),
        capabilities: vec!["http".into()],
        ..entry.clone()
    };
    assert!(entry
        .check_compatibility()
        .unwrap_err()
        .to_string()
        .contains("auth"));
    let entry = CatalogVersionEntry {
        auth: Some(HttpConnectorAuth::None {}),
        capabilities: vec!["http".into(), "websocket".into()],
        ..entry
    };
    let cap_error = entry.check_compatibility().unwrap_err().to_string();
    assert!(cap_error.contains("capability"), "{cap_error}");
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

#[tokio::test]
async fn switch_diff_includes_before_and_after_facts_for_changed_operations() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    let (package, _, _) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .await
    .unwrap();
    let current_lock = package.lock;
    let mut target_lock = current_lock.clone();
    target_lock.version = "1.1.0".to_owned();

    let before_facts = OperationFacts {
        method: "GET".to_owned(),
        path: "/invoices".to_owned(),
        parameters: json!([
            {"name": "limit", "in": "query", "schema": {"type": "integer"}}
        ]),
        request_body: Value::Null,
    };
    let after_facts = OperationFacts {
        method: "GET".to_owned(),
        path: "/invoices".to_owned(),
        parameters: json!([
            {"name": "limit", "in": "query", "schema": {"type": "integer"}},
            {"name": "currency", "in": "query", "required": true, "schema": {"type": "string"}}
        ]),
        request_body: json!({
            "required": false,
            "content": {
                "application/json": {
                    "schema": {"type": "object"}
                }
            }
        }),
    };

    let mut current_ops = BTreeMap::new();
    current_ops.insert("listInvoices".to_owned(), before_facts.clone());
    let mut target_ops = BTreeMap::new();
    target_ops.insert("listInvoices".to_owned(), after_facts.clone());

    let diff = compute_switch_diff(
        "billing",
        &current_lock,
        &current_ops,
        &target_lock,
        &target_ops,
        &[],
    );

    assert!(diff.operations_added.is_empty());
    assert!(diff.operations_removed.is_empty());
    assert_eq!(diff.operations_changed.len(), 1);
    let changed = &diff.operations_changed[0];
    assert_eq!(changed.operation_id, "listInvoices");
    assert_eq!(
        changed.fields,
        vec!["parameters".to_owned(), "request_body".to_owned()]
    );
    assert_eq!(changed.from, before_facts);
    assert_eq!(changed.to, after_facts);

    let serialized = serde_json::to_value(changed).unwrap();
    assert_eq!(serialized["from"]["parameters"], before_facts.parameters);
    assert_eq!(serialized["to"]["parameters"], after_facts.parameters);
    assert_eq!(serialized["from"]["request_body"], Value::Null);
    assert_eq!(serialized["to"]["request_body"], after_facts.request_body);
}

#[tokio::test]
async fn switch_diff_maps_exact_openapi_tool_grants_for_retained_newly_covered_and_inert_operations(
) {
    let home = tempfile::tempdir().unwrap();
    let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
    install_billing_v1(home.path(), &origin).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (connector, entry, _) = index.version("billing", Some("2.0.0")).unwrap();
    let staged_v2 = stage_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        connector,
        entry,
    )
    .await
    .unwrap();
    let (v1_package, _v1_doc, v1_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .await
    .unwrap();

    // Exact grant for an operation unchanged across versions (GET /invoices -> listInvoices)
    // must stay active (not listed in grants_becoming_inert) and require no new allow_operation.
    let retained_bindings = vec![ConnectorBindingConfigFile {
        agent_id: "main".into(),
        connector_id: "billing-api".into(),
        tools: vec!["get:/invoices".into()],
        events: vec![],
    }];
    let retained_diff = compute_switch_diff(
        "billing-api",
        &v1_package.lock,
        &v1_ops,
        &staged_v2.lock,
        &staged_v2.operations,
        &retained_bindings,
    );
    assert!(
        retained_diff.grants_becoming_inert.is_empty(),
        "unchanged exact grant must not become inert: {:?}",
        retained_diff.grants_becoming_inert
    );
    assert!(retained_diff.newly_covered_operations.is_empty());

    // Exact grant that did not exist in v1 (POST /invoices) but is covered in v2
    // must enter newly_covered_operations using its operationId (consistent with wildcard
    // and --allow-operation) and must not be marked inert.
    let newly_covered_bindings = vec![ConnectorBindingConfigFile {
        agent_id: "main".into(),
        connector_id: "billing-api".into(),
        tools: vec!["get:/invoices".into(), "post:/invoices".into()],
        events: vec![],
    }];
    let newly_covered_diff = compute_switch_diff(
        "billing-api",
        &v1_package.lock,
        &v1_ops,
        &staged_v2.lock,
        &staged_v2.operations,
        &newly_covered_bindings,
    );
    assert!(newly_covered_diff.grants_becoming_inert.is_empty());
    assert_eq!(
        newly_covered_diff.newly_covered_operations,
        vec!["createInvoice".to_owned()]
    );

    // Rollback v2 -> v1: retained exact grant stays active, removed exact grant maps to its
    // operationId in grants_becoming_inert, and an unknown grant stays visible as-is.
    let rollback_bindings = vec![ConnectorBindingConfigFile {
        agent_id: "main".into(),
        connector_id: "billing-api".into(),
        tools: vec![
            "get:/invoices".into(),
            "post:/invoices".into(),
            "delete:/unknown".into(),
        ],
        events: vec![],
    }];
    let rollback_diff = compute_switch_diff(
        "billing-api",
        &staged_v2.lock,
        &staged_v2.operations,
        &v1_package.lock,
        &v1_ops,
        &rollback_bindings,
    );
    assert!(rollback_diff.newly_covered_operations.is_empty());
    assert_eq!(
        rollback_diff.grants_becoming_inert,
        vec!["createInvoice".to_owned(), "delete:/unknown".to_owned()]
    );
}

// ---------------------------------------------------------------------------
// Custom import and export (stage 3 of #5351)
// ---------------------------------------------------------------------------

fn custom_import_request(input: CustomImportInput) -> CustomImportRequest {
    CustomImportRequest {
        id: "billing-custom".to_owned(),
        version: "1.0.0".to_owned(),
        name: None,
        summary: None,
        base_url: "https://api.billing.example.com".to_owned(),
        auth: HttpConnectorAuth::Bearer {},
        input,
    }
}

#[tokio::test]
async fn custom_import_stores_a_verified_local_version() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    let request = custom_import_request(CustomImportInput::Document {
        bytes: V1_SCHEMA.as_bytes().to_vec(),
    });
    let (outcome, lock) = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    assert!(matches!(outcome, InstallOutcome::Installed));
    assert_eq!(lock.source, ConnectorPackageSource::Custom);
    assert_eq!(lock.origin, "custom:paste");
    assert_eq!(lock.auth_type, "bearer");
    assert_eq!(lock.name, "Billing API", "name defaults to info.title");
    assert_eq!(
        lock.summary, "Example billing service for the Holon connector catalog.",
        "summary defaults to info.description"
    );

    // The full local copy and the digest lock live in the custom store.
    let dir = home
        .path()
        .join("connector-packages/custom/billing-custom/1.0.0");
    assert_eq!(
        std::fs::read(dir.join("openapi.yaml")).unwrap(),
        V1_SCHEMA.as_bytes()
    );
    let manifest = std::fs::read_to_string(dir.join("connector.yaml")).unwrap();
    assert!(manifest.contains("formatVersion: 1"));
    assert!(manifest.contains("id: billing-custom"));
    assert!(manifest.contains("type: bearer"));
    assert!(dir.join("package-lock.json").exists());

    // The imported version loads offline through the instance path.
    let package = load_package(
        home.path(),
        ConnectorPackageSource::Custom,
        "billing-custom",
        "1.0.0",
    )
    .unwrap();
    let document = load_package_document(&package).await.unwrap();
    assert!(document.pointer("/paths/~1invoices/get").is_some());

    // Re-importing the same content is an idempotent no-op.
    let (outcome, repeat) = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    assert!(matches!(outcome, InstallOutcome::AlreadyPresent));
    assert_eq!(repeat.files, lock.files);
}

#[tokio::test]
async fn custom_import_rejects_external_references_with_position() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    let external = concat!(
        "openapi: 3.0.3\n",
        "info:\n",
        "  title: Broken\n",
        "  version: 1.0.0\n",
        "servers:\n",
        "  - url: https://api.billing.example.com\n",
        "paths:\n",
        "  /invoices:\n",
        "    get:\n",
        "      operationId: listInvoices\n",
        "      responses:\n",
        "        '200':\n",
        "          description: ok\n",
        "          content:\n",
        "            application/json:\n",
        "              schema:\n",
        "                $ref: 'https://schemas.example.com/invoice.json'\n",
        "components:\n",
        "  schemas:\n",
        "    local:\n",
        "      $ref: '#/components/schemas/other'\n",
        "    other:\n",
        "      type: object\n",
    );
    let request = custom_import_request(CustomImportInput::Document {
        bytes: external.as_bytes().to_vec(),
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("paths//invoices/get/responses/200/content/application/json/schema/$ref"),
        "error names the reference position: {message}"
    );
    assert!(message.contains("https://schemas.example.com/invoice.json"));
    // Nothing is left behind by a rejected import.
    assert!(
        !home
            .path()
            .join("connector-packages/custom/billing-custom")
            .exists(),
        "a rejected import leaves no half-finished package"
    );

    // An in-document reference alone imports fine.
    let local_only = external.replace(
        "$ref: 'https://schemas.example.com/invoice.json'",
        "type: object",
    );
    let request = custom_import_request(CustomImportInput::Document {
        bytes: local_only.as_bytes().to_vec(),
    });
    let (outcome, _) = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    assert!(matches!(outcome, InstallOutcome::Installed));
}

#[tokio::test]
async fn custom_import_rejects_same_version_with_different_content() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    let request = custom_import_request(CustomImportInput::Document {
        bytes: V1_SCHEMA.as_bytes().to_vec(),
    });
    import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();

    // Same version, different document bytes: rejected, not overwritten.
    let changed = V1_SCHEMA.replace(
        "List invoices for the authenticated account",
        "List invoices",
    );
    let request = custom_import_request(CustomImportInput::Document {
        bytes: changed.as_bytes().to_vec(),
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("already installed with different content"),
        "{}",
        error
    );
    // The store still holds the first content.
    let package = load_package(
        home.path(),
        ConnectorPackageSource::Custom,
        "billing-custom",
        "1.0.0",
    )
    .unwrap();
    let document = load_package_document(&package).await.unwrap();
    assert_eq!(
        document
            .pointer("/paths/~1invoices/get/summary")
            .and_then(Value::as_str),
        Some("List invoices for the authenticated account")
    );

    // The change imports as a new version instead.
    let request = CustomImportRequest {
        version: "1.0.1".to_owned(),
        input: CustomImportInput::Document {
            bytes: changed.as_bytes().to_vec(),
        },
        ..request
    };
    let (outcome, _) = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    assert!(matches!(outcome, InstallOutcome::Installed));
    assert!(
        load_package(
            home.path(),
            ConnectorPackageSource::Custom,
            "billing-custom",
            "1.0.0",
        )
        .is_ok()
            && load_package(
                home.path(),
                ConnectorPackageSource::Custom,
                "billing-custom",
                "1.0.1",
            )
            .is_ok(),
        "both versions remain installed"
    );
}

#[tokio::test]
async fn custom_import_supports_only_none_and_bearer_auth() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    for auth in [
        HttpConnectorAuth::Basic {},
        HttpConnectorAuth::Headers {
            fields: Vec::new(),
            headers: Vec::new(),
        },
    ] {
        let request = custom_import_request(CustomImportInput::Document {
            bytes: V1_SCHEMA.as_bytes().to_vec(),
        });
        let request = CustomImportRequest { auth, ..request };
        let error = import_custom_package(&http, home.path(), &request)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("custom packages support none or bearer auth only"),
            "{error}"
        );
    }
    // Anonymous imports load with no credential reference.
    let request = custom_import_request(CustomImportInput::Document {
        bytes: V1_SCHEMA.as_bytes().to_vec(),
    });
    let request = CustomImportRequest {
        auth: HttpConnectorAuth::None {},
        ..request
    };
    let (outcome, lock) = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    assert!(matches!(outcome, InstallOutcome::Installed));
    assert_eq!(lock.auth_type, "none");
    lock.validate_credential(None).unwrap();
}

#[tokio::test]
async fn custom_export_returns_secret_free_files_only() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    let request = custom_import_request(CustomImportInput::Document {
        bytes: V1_SCHEMA.as_bytes().to_vec(),
    });
    import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    let files = export_package(
        home.path(),
        ConnectorPackageSource::Custom,
        "billing-custom",
        "1.0.0",
    )
    .await
    .unwrap();
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["openapi.yaml", "connector.yaml"]);
    assert!(!paths.contains(&"package-lock.json"));
    assert_eq!(files[0].bytes, V1_SCHEMA.as_bytes());
    for file in &files {
        assert!(
            !String::from_utf8_lossy(&file.bytes)
                .to_lowercase()
                .contains("credential"),
            "declarative files only"
        );
    }

    // A corrupted copy cannot export.
    std::fs::write(
        home.path()
            .join("connector-packages/custom/billing-custom/1.0.0/openapi.yaml"),
        "tampered",
    )
    .unwrap();
    let error = export_package(
        home.path(),
        ConnectorPackageSource::Custom,
        "billing-custom",
        "1.0.0",
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("corrupted"), "{error}");
}

#[tokio::test]
async fn custom_import_from_url_bounds_and_sanitizes_the_fetch() {
    let home = tempfile::tempdir().unwrap();
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_doc = counter.clone();
    let app = Router::new()
        .route(
            "/doc",
            get(move || {
                let counter = counter_for_doc.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    V1_SCHEMA.to_owned()
                }
            }),
        )
        .route(
            "/redirect",
            get(|| async { axum::response::Redirect::to("/doc") }),
        )
        .route(
            "/hang",
            get(|| async {
                std::future::pending::<()>().await;
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let origin = format!("http://{addr}");

    let http = catalog_http_client().unwrap();
    // A happy fetch through a URL carrying a sensitive parameter.
    let request = custom_import_request(CustomImportInput::Url {
        url: format!("{origin}/doc?token=seekrit"),
    });
    let (outcome, lock) = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    assert!(matches!(outcome, InstallOutcome::Installed));
    assert_eq!(lock.origin, format!("{origin}/doc"), "query stripped");
    assert!(!lock.origin.contains("seekrit"));
    let lock_text = std::fs::read_to_string(
        home.path()
            .join("connector-packages/custom/billing-custom/1.0.0/package-lock.json"),
    )
    .unwrap();
    assert!(
        !lock_text.contains("seekrit"),
        "no sensitive URL params on disk"
    );
    assert!(counter.load(Ordering::SeqCst) >= 1);

    // Redirects are never followed.
    let request = custom_import_request(CustomImportInput::Url {
        url: format!("{origin}/redirect"),
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("redirect"), "{error}");

    // Non-loopback plain HTTP and embedded credentials are rejected before
    // any connection.
    for url in ["http://10.0.0.1/doc", "https://user:pass@example.com/doc"] {
        let request = custom_import_request(CustomImportInput::Url {
            url: url.to_owned(),
        });
        let error = import_custom_package(&http, home.path(), &request)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("credentials"), "{url}: {error}");
    }

    // A hanging origin times out within the client bounds.
    let bounded = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(1))
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let request = custom_import_request(CustomImportInput::Url {
        url: format!("{origin}/hang"),
    });
    let started = std::time::Instant::now();
    let error = import_custom_package(&bounded, home.path(), &request)
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "bounded fetch took {:?}",
        started.elapsed()
    );
    assert!(
        error.to_string().contains("timed out"),
        "timeout reason missing from the error chain: {error:?}"
    );
}

#[tokio::test]
async fn custom_import_rejects_documents_over_the_size_cap() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    let mut bytes = vec![b' '; CUSTOM_IMPORT_MAX_BYTES as usize + 1];
    bytes[..V1_SCHEMA.len()].copy_from_slice(V1_SCHEMA.as_bytes());
    let request = custom_import_request(CustomImportInput::Document { bytes });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("exceeds the"), "{error}");
}

#[tokio::test]
async fn custom_import_url_connect_failure_omits_the_query_from_errors() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    // Reserve a port, then close it: the fetch fails at connect, the
    // branch where the raw transport error used to carry the full URL.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = listener.local_addr().unwrap();
    drop(listener);
    let request = custom_import_request(CustomImportInput::Url {
        url: format!("http://{closed}/doc.json?token=seekrit"),
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    let chain = format!("{error:#}");
    assert!(chain.contains("unreachable"), "{chain}");
    assert!(
        !chain.contains("seekrit") && !chain.contains("token="),
        "query parameters leaked into the error chain: {chain}"
    );
}

#[tokio::test]
async fn custom_import_url_body_failure_omits_the_query_from_errors() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    // A hand-rolled origin that answers 200 with a Content-Length it never
    // delivers: the fetch fails while reading the body, after the URL has
    // been attached to the transport error.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0u8; 2048];
            let _ = socket.read(&mut buffer).await;
            let response = b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\npartial";
            let _ = socket.write_all(response).await;
        }
    });
    let request = custom_import_request(CustomImportInput::Url {
        url: format!("http://{addr}/doc.json?token=seekrit"),
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    let chain = format!("{error:#}");
    assert!(
        chain.contains("import document read failed"),
        "expected the body-read failure branch: {chain}"
    );
    assert!(
        !chain.contains("seekrit") && !chain.contains("token="),
        "query parameters leaked into the error chain: {chain}"
    );
}

#[tokio::test]
async fn custom_import_from_file_reads_regular_files_under_the_cap() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    let file_path = home.path().join("document.yaml");
    std::fs::write(&file_path, V1_SCHEMA).unwrap();
    let request = custom_import_request(CustomImportInput::File { path: file_path });
    let (outcome, lock) = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap();
    assert!(matches!(outcome, InstallOutcome::Installed));
    assert_eq!(lock.origin, "custom:file");

    // A file over the cap is rejected from metadata, before any byte is
    // read into memory: the error names the actual file size.
    let oversized_path = home.path().join("oversized.yaml");
    let oversized = std::fs::File::create(&oversized_path).unwrap();
    oversized.set_len(CUSTOM_IMPORT_MAX_BYTES + 1).unwrap();
    drop(oversized);
    let request = custom_import_request(CustomImportInput::File {
        path: oversized_path,
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains(&format!(
            "is {} bytes, exceeds the",
            CUSTOM_IMPORT_MAX_BYTES + 1
        )),
        "expected the metadata size rejection: {error}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn custom_import_from_file_rejects_special_files_without_blocking() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();

    // A FIFO would block the open forever: it must be rejected from
    // metadata before any read.
    let fifo_path = home.path().join("fifo.yaml");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .unwrap();
    assert!(status.success());
    let request = custom_import_request(CustomImportInput::File { path: fifo_path });
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        import_custom_package(&http, home.path(), &request),
    )
    .await
    .expect("importing a FIFO must fail fast, not block")
    .unwrap_err();
    assert!(error.to_string().contains("not a regular file"), "{error}");

    // Device files stream without end and are rejected the same way.
    let request = custom_import_request(CustomImportInput::File {
        path: "/dev/zero".into(),
    });
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        import_custom_package(&http, home.path(), &request),
    )
    .await
    .expect("importing a device file must fail fast, not stream")
    .unwrap_err();
    assert!(error.to_string().contains("not a regular file"), "{error}");
}

#[tokio::test]
async fn custom_import_rejects_empty_and_duplicate_operation_ids() {
    let home = tempfile::tempdir().unwrap();
    let http = catalog_http_client().unwrap();
    // An empty operationId is present but names no operation; a duplicate
    // would silently overwrite the first in the manifest inventory.
    let empty = V1_SCHEMA.replace("operationId: listInvoices", "operationId: ''");
    let request = custom_import_request(CustomImportInput::Document {
        bytes: empty.as_bytes().to_vec(),
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("empty operationId"), "{error}");

    let duplicated = V1_SCHEMA.replacen(
        "paths:",
        "paths:\n  /duplicates:\n    get:\n      operationId: listInvoices\n      responses:\n        '200':\n          description: ok",
        1,
    );
    let request = custom_import_request(CustomImportInput::Document {
        bytes: duplicated.as_bytes().to_vec(),
    });
    let error = import_custom_package(&http, home.path(), &request)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("used by more than one operation"),
        "{error}"
    );
}
