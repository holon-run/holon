//! Stage 5 (#5460) unit tests: single-array mixed catalog parsing, MCP stdio
//! manifest validation, host-owned trusted plugin resolution, credential
//! isolation, integrity verification, and MCP upgrade/rollback diffs.
//! Stage 5 (#5503) extends them with the Holon-Home plugin layout, the
//! trusted Node launch path, neutralized child env, and required fields.

use super::trusted_plugins::{
    plugin_entry_path, register_test_trusted_plugin, register_test_trusted_plugins,
    resolve_mcp_package_launch, trusted_node_path, verify_local_plugin_integrity,
    verify_trusted_node, TrustedConfigMapping, TrustedCredentialMapping, TrustedPluginEntry,
    NEUTRALIZED_CHILD_ENV,
};
use super::*;
use axum::response::IntoResponse;
use axum::{routing::get, Router};
use holon_config::{
    HttpConnectorAuth, HttpCredentialBinding, HttpCredentialField, HttpCredentialHeader,
    OAuthCredentialState,
};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const BILLING_V1_MANIFEST: &str =
    include_str!("../../../../../connectors/billing/1.0.0/connector.yaml");
const BILLING_V1_SCHEMA: &str =
    include_str!("../../../../../connectors/billing/1.0.0/openapi.yaml");
const BILLING_V1_README: &str = include_str!("../../../../../connectors/billing/1.0.0/README.md");

const MCP_V1_MANIFEST: &str = r#"formatVersion: 1
id: demo-mcp
version: 1.0.0
name: Demo MCP
summary: Isolated stdio plugin fixture.
description: README.md
protocol: mcp
transport: stdio
plugin:
  id: demo-plugin
  version: 1.2.3
config:
  - name: logLevel
    type: enum
    values:
      - debug
      - info
    default: info
  - name: maxItems
    type: integer
    default: "10"
  - name: dryRun
    type: boolean
    default: "false"
credentials:
  - name: apiToken
    sensitive: true
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#;

const MCP_V2_MANIFEST: &str = r#"formatVersion: 1
id: demo-mcp
version: 2.0.0
name: Demo MCP
summary: Isolated stdio plugin fixture v2.
description: README.md
protocol: mcp
transport: stdio
plugin:
  id: demo-plugin
  version: 1.2.4
config:
  - name: logLevel
    type: enum
    values:
      - debug
      - info
    default: debug
  - name: region
    type: string
    default: us
credentials:
  - name: apiToken
    sensitive: true
  - name: secondaryKey
    sensitive: true
permissions:
  - tools
  - resources
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#;

const MCP_README: &str = "# Demo MCP\n\nIsolated stdio fixture.\n";

/// Write one fake trusted Node runtime at the fixed trusted location.
fn write_fake_trusted_node(home: &Path) -> PathBuf {
    let path = home.join("mcp-plugins").join("node");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
    }
    path
}

/// Write one self-contained single-file plugin entry under the trusted layout
/// `<home>/mcp-plugins/<id>/<version>/<entry>` and return its path + digest.
fn write_plugin_entry(home: &Path, id: &str, version: &str, body: &[u8]) -> (PathBuf, String) {
    let dir = home.join("mcp-plugins").join(id).join(version);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.js");
    std::fs::write(&path, body).unwrap();
    (path, sha256_hex(body))
}

fn trusted_demo_entry(
    version: &str,
    integrity_sha256: String,
    api_token_env: &str,
    extra_cred: bool,
    allow_resources: bool,
) -> TrustedPluginEntry {
    let mut allowed_config = BTreeMap::from([
        (
            "logLevel".to_owned(),
            TrustedConfigMapping {
                field_type: McpConfigFieldType::Enum,
                allowed_values: Some(vec!["debug".into(), "info".into()]),
                env_var: "DEMO_LOG_LEVEL".into(),
                required: true,
            },
        ),
        (
            "maxItems".to_owned(),
            TrustedConfigMapping {
                field_type: McpConfigFieldType::Integer,
                allowed_values: None,
                env_var: "DEMO_MAX_ITEMS".into(),
                required: false,
            },
        ),
        (
            "dryRun".to_owned(),
            TrustedConfigMapping {
                field_type: McpConfigFieldType::Boolean,
                allowed_values: None,
                env_var: "DEMO_DRY_RUN".into(),
                required: false,
            },
        ),
        (
            "region".to_owned(),
            TrustedConfigMapping {
                field_type: McpConfigFieldType::String,
                allowed_values: None,
                env_var: "DEMO_REGION".into(),
                required: false,
            },
        ),
    ]);
    if !extra_cred {
        allowed_config.remove("region");
    }
    let mut allowed_credentials = BTreeMap::from([(
        "apiToken".to_owned(),
        TrustedCredentialMapping {
            env_var: api_token_env.to_owned(),
            required: true,
        },
    )]);
    if extra_cred {
        allowed_credentials.insert(
            "secondaryKey".to_owned(),
            TrustedCredentialMapping {
                env_var: "DEMO_SECONDARY_KEY".into(),
                required: true,
            },
        );
    }
    let mut allowed_permissions = BTreeSet::from([McpPermission::Tools]);
    if allow_resources {
        allowed_permissions.insert(McpPermission::Resources);
    }
    TrustedPluginEntry {
        id: "demo-plugin".into(),
        version: version.to_owned(),
        entry_file: "plugin.js".into(),
        fixed_args: vec!["--stdio".into()],
        integrity_sha256,
        allowed_config,
        allowed_credentials,
        allowed_permissions,
        install_hint: format!("install demo-plugin@{version} locally"),
    }
}

fn file_records(files: &[(&str, Vec<u8>)]) -> Vec<Value> {
    files
        .iter()
        .map(|(path, bytes)| {
            json!({
                "path": path,
                "bytes": bytes.len(),
                "sha256": sha256_hex(bytes),
            })
        })
        .collect()
}

fn mixed_catalog_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "billing/1.0.0/connector.yaml",
            BILLING_V1_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "billing/1.0.0/openapi.yaml",
            BILLING_V1_SCHEMA.as_bytes().to_vec(),
        ),
        (
            "billing/1.0.0/README.md",
            BILLING_V1_README.as_bytes().to_vec(),
        ),
        (
            "demo-mcp/1.0.0/connector.yaml",
            MCP_V1_MANIFEST.as_bytes().to_vec(),
        ),
        ("demo-mcp/1.0.0/README.md", MCP_README.as_bytes().to_vec()),
        (
            "demo-mcp/2.0.0/connector.yaml",
            MCP_V2_MANIFEST.as_bytes().to_vec(),
        ),
        ("demo-mcp/2.0.0/README.md", MCP_README.as_bytes().to_vec()),
    ]
}

fn mixed_catalog_index() -> Value {
    let files = mixed_catalog_files();
    let billing_v1 = &files[0..3];
    let mcp_v1 = &files[3..5];
    let mcp_v2 = &files[5..7];
    json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [
            {
                "id": "billing",
                "name": "Billing",
                "summary": "Example billing service.",
                "protocol": "openapi3",
                "versions": [{
                    "version": "1.0.0",
                    "baseUrl": "https://api.billing.example.com",
                    "auth": {"type": "bearer"},
                    "requires": {"capabilities": ["http", "openapi3"]},
                    "description": "README.md",
                    "files": file_records(billing_v1),
                    "operations": [{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}],
                }],
            },
            {
                "id": "demo-mcp",
                "name": "Demo MCP",
                "summary": "Isolated stdio plugin fixture.",
                "protocol": "mcp",
                "versions": [
                    {
                        "version": "1.0.0",
                        "transport": "stdio",
                        "plugin": {"id": "demo-plugin", "version": "1.2.3"},
                        "config": [
                            {"name": "logLevel", "type": "enum", "values": ["debug", "info"], "default": "info"},
                            {"name": "maxItems", "type": "integer", "default": "10"},
                            {"name": "dryRun", "type": "boolean", "default": "false"},
                        ],
                        "credentials": [{"name": "apiToken", "sensitive": true}],
                        "permissions": ["tools"],
                        "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                        "description": "README.md",
                        "files": file_records(mcp_v1),
                    },
                    {
                        "version": "2.0.0",
                        "transport": "stdio",
                        "plugin": {"id": "demo-plugin", "version": "1.2.4"},
                        "config": [
                            {"name": "logLevel", "type": "enum", "values": ["debug", "info"], "default": "debug"},
                            {"name": "region", "type": "string", "default": "us"},
                        ],
                        "credentials": [
                            {"name": "apiToken", "sensitive": true},
                            {"name": "secondaryKey", "sensitive": true},
                        ],
                        "permissions": ["tools", "resources"],
                        "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                        "description": "README.md",
                        "files": file_records(mcp_v2),
                    },
                ],
            },
        ],
    })
}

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

#[tokio::test]
async fn mixed_catalog_parses_both_protocols_and_installs_billing_and_trusted_mcp() {
    let home = tempfile::tempdir().unwrap();
    let (_entry, sha) = write_plugin_entry(home.path(), "demo-plugin", "1.2.3", b"v1-plugin");
    let _guard = register_test_trusted_plugin(
        home.path(),
        trusted_demo_entry("1.2.3", sha, "DEMO_API_TOKEN", false, false),
    );
    let (origin, counter) = serve_catalog(mixed_catalog_index(), mixed_catalog_files()).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();

    assert_eq!(index.connectors.len(), 2);
    assert_eq!(index.connector("billing").unwrap().protocol, "openapi3");
    assert_eq!(index.connector("demo-mcp").unwrap().protocol, "mcp");

    // OpenAPI Billing installs and verifies from the mixed catalog.
    let (billing, billing_v1, _) = index.version("billing", Some("1.0.0")).unwrap();
    let (outcome, billing_lock) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        billing,
        billing_v1,
    )
    .await
    .unwrap();
    assert_eq!(outcome, InstallOutcome::Installed);
    assert_eq!(billing_lock.protocol, "openapi3");
    let loaded_billing = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "billing",
        "1.0.0",
    )
    .unwrap();
    assert!(load_package_document(&loaded_billing).await.is_ok());

    // Trusted MCP stdio package installs and verifies without spawning a subprocess.
    let (demo, demo_v1, _) = index.version("demo-mcp", Some("1.0.0")).unwrap();
    let (outcome, mcp_lock) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        demo,
        demo_v1,
    )
    .await
    .unwrap();
    assert_eq!(outcome, InstallOutcome::Installed);
    assert_eq!(mcp_lock.protocol, "mcp");
    assert_eq!(mcp_lock.mcp.as_ref().unwrap().plugin.id, "demo-plugin");
    assert_eq!(mcp_lock.mcp.as_ref().unwrap().plugin.version, "1.2.3");

    // Offline load and secret-free export never hit the origin.
    let hits_before_offline = counter.load(Ordering::SeqCst);
    let loaded_mcp = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-mcp",
        "1.0.0",
    )
    .unwrap();
    assert!(loaded_mcp.lock.is_mcp());
    let exported = export_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-mcp",
        "1.0.0",
    )
    .await
    .unwrap();
    let exported_paths: Vec<&str> = exported.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(exported_paths, vec!["connector.yaml", "README.md"]);
    assert_eq!(counter.load(Ordering::SeqCst), hits_before_offline);
}

#[test]
fn parse_catalog_index_rejects_top_level_mcp_protocol_switching_cap_mismatch_and_injection() {
    // 1. Top-level `mcp` key is rejected.
    let mut with_top_mcp = mixed_catalog_index();
    with_top_mcp["mcp"] = json!([]);
    let err = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&with_top_mcp).unwrap(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("top-level 'mcp'"), "{err}");

    // 2. Duplicate connector id (including protocol switch across entries) is rejected.
    let mut dup_id = mixed_catalog_index();
    dup_id["connectors"][1]["id"] = json!("billing");
    let err = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&dup_id).unwrap(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("duplicate connector id"), "{err}");

    // 3. Version-level protocol override is rejected.
    let mut version_proto = mixed_catalog_index();
    version_proto["connectors"][0]["versions"][0]["protocol"] = json!("mcp");
    let err = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&version_proto).unwrap(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("must not declare its own protocol"),
        "{err}"
    );

    // 4. Closed per-protocol capabilities.
    for (connector_idx, bad_caps) in [
        (0, json!(["http", "mcp-stdio"])),
        (0, json!(["mcp"])),
        (1, json!(["mcp"])),
        (1, json!(["mcp", "mcp-stdio", "http"])),
        (1, json!(["http", "openapi3"])),
        (1, json!(["mcp", "teleport"])),
    ] {
        let mut idx = mixed_catalog_index();
        idx["connectors"][connector_idx]["versions"][0]["requires"]["capabilities"] = bad_caps;
        assert!(
            parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&idx).unwrap())
                .is_err(),
            "expected capability rejection for connector index {connector_idx}"
        );
    }

    // 5. Command-injection fields and floating plugin versions are rejected.
    for key in ["command", "args", "env", "script", "npx", "downloadUrl"] {
        let mut idx = mixed_catalog_index();
        idx["connectors"][1]["versions"][0][key] = json!("npx -y evil");
        let err = parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&idx).unwrap())
            .unwrap_err();
        assert!(
            err.to_string().contains("must not declare command"),
            "{key}: {err}"
        );
    }

    for floating in ["latest", "^1.2.3", "1.x", "1.2"] {
        let mut idx = mixed_catalog_index();
        idx["connectors"][1]["versions"][0]["plugin"]["version"] = json!(floating);
        assert!(
            parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&idx).unwrap())
                .is_err(),
            "floating version {floating} should be rejected"
        );
    }

    // 6. Non-stdio transport and sensitive: false are rejected.
    let mut bad_transport = mixed_catalog_index();
    bad_transport["connectors"][1]["versions"][0]["transport"] = json!("sse");
    assert!(parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&bad_transport).unwrap()
    )
    .is_err());

    let mut non_sensitive = mixed_catalog_index();
    non_sensitive["connectors"][1]["versions"][0]["credentials"][0]["sensitive"] = json!(false);
    assert!(parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&non_sensitive).unwrap()
    )
    .is_err());
}

#[tokio::test]
async fn untrusted_plugin_overprivileged_mapping_missing_and_tampered_binary_fail_closed() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _) = serve_catalog(mixed_catalog_index(), mixed_catalog_files()).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (demo, demo_v1, _) = index.version("demo-mcp", Some("1.0.0")).unwrap();

    // 1. Unknown / untrusted plugin is rejected before installing anything.
    let err = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        demo,
        demo_v1,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("audited plugin mapping"),
        "unexpected error: {err}"
    );
    assert!(!package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-mcp",
        "1.0.0"
    )
    .exists());

    // 2. Over-privileged manifest (requests permission / config / slot outside audited mapping).
    let (entry_path, sha) = write_plugin_entry(home.path(), "demo-plugin", "1.2.3", b"real-plugin");
    let mut narrow_entry = trusted_demo_entry("1.2.3", sha.clone(), "DEMO_API_TOKEN", false, false);
    narrow_entry.allowed_credentials.clear();
    {
        let _guard = register_test_trusted_plugin(home.path(), narrow_entry);
        let err = demo_v1.check_compatibility(home.path()).unwrap_err();
        assert!(
            err.to_string().contains("credential slot 'apiToken'"),
            "unexpected error: {err}"
        );
    }

    // 3. Trusted plugin installs, then missing or tampered local artifact fails integrity check.
    let entry = trusted_demo_entry("1.2.3", sha, "DEMO_API_TOKEN", false, false);
    let _guard = register_test_trusted_plugin(home.path(), entry.clone());
    install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        demo,
        demo_v1,
    )
    .await
    .unwrap();

    // Tamper the local plugin binary -> integrity mismatch, zero subprocesses.
    std::fs::write(&entry_path, b"tampered-plugin").unwrap();
    let err = verify_local_plugin_integrity(home.path(), &entry).unwrap_err();
    assert!(
        err.to_string()
            .contains("failed local integrity verification"),
        "{err}"
    );

    // Delete the local plugin binary -> explicit dependency-preparation message, no npx fallback.
    std::fs::remove_file(&entry_path).unwrap();
    let err = verify_local_plugin_integrity(home.path(), &entry).unwrap_err();
    assert!(err.to_string().contains("missing locally"), "{err}");
    assert!(err.to_string().contains("npx -y"), "{err}");
}

#[test]
fn mcp_credential_isolation_rejects_http_bound_profiles_and_validates_typed_config() {
    let home = tempfile::tempdir().unwrap();
    let node_path = write_fake_trusted_node(home.path());
    let (entry_path, sha) =
        write_plugin_entry(home.path(), "demo-plugin", "1.2.3", b"plugin-bytes");
    let entry = trusted_demo_entry("1.2.3", sha, "DEMO_API_TOKEN", false, false);
    let _guard = register_test_trusted_plugin(home.path(), entry);

    let index = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&mixed_catalog_index()).unwrap(),
    )
    .unwrap();
    let (_, demo_v1, _) = index.version("demo-mcp", Some("1.0.0")).unwrap();
    let spec = demo_v1.mcp.as_ref().unwrap();

    // HTTP-bound credential profile MUST be rejected.
    let http_bound = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::from([("apiToken".into(), "fake-http-secret".into())]),
        headers: BTreeMap::from([("x-api-key".into(), "{{apiToken}}".into())]),
        http_binding: Some(HttpCredentialBinding {
            target: "https://api.example.com".into(),
            auth: HttpConnectorAuth::Headers {
                fields: vec![HttpCredentialField {
                    name: "apiToken".into(),
                    sensitive: true,
                }],
                headers: vec![HttpCredentialHeader {
                    name: "X-API-Key".into(),
                    template: "{{apiToken}}".into(),
                }],
            },
        }),
        oauth: None,
    };
    let err = resolve_mcp_package_launch(home.path(), spec, &BTreeMap::new(), Some(&http_bound))
        .unwrap_err();
    assert!(err.to_string().contains("bound to an HTTP target"), "{err}");
    assert!(!err.to_string().contains("fake-http-secret"));

    // OAuth profile MUST be rejected.
    let oauth_profile = CredentialProfileFile {
        kind: CredentialKind::BearerToken,
        material: "oauth-token".into(),
        username: None,
        password: None,
        fields: BTreeMap::new(),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: Some(OAuthCredentialState::default()),
    };
    assert!(
        resolve_mcp_package_launch(home.path(), spec, &BTreeMap::new(), Some(&oauth_profile))
            .is_err()
    );

    // Valid non-HTTP-bound profile + typed config resolves cleanly.
    let valid_profile = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::from([("apiToken".into(), "fake-mcp-secret".into())]),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    let launch = resolve_mcp_package_launch(
        home.path(),
        spec,
        &BTreeMap::from([
            ("logLevel".into(), "debug".into()),
            ("maxItems".into(), "42".into()),
            ("dryRun".into(), "true".into()),
        ]),
        Some(&valid_profile),
    )
    .unwrap();
    // The launch program is always the trusted Node runtime with the fixed
    // host arguments followed by the resolved entry file; never PATH.
    assert_eq!(launch.program, node_path.to_str().unwrap());
    assert_eq!(
        launch.args,
        vec![
            "--stdio".to_owned(),
            entry_path.to_str().unwrap().to_owned()
        ]
    );
    // Host-neutralized capability env names are forced inert.
    for name in NEUTRALIZED_CHILD_ENV {
        assert_eq!(
            launch.env_overrides.get(*name).map(String::as_str),
            Some("")
        );
    }
    assert_eq!(
        launch
            .env_overrides
            .get("DEMO_LOG_LEVEL")
            .map(String::as_str),
        Some("debug")
    );
    assert_eq!(
        launch
            .env_overrides
            .get("DEMO_MAX_ITEMS")
            .map(String::as_str),
        Some("42")
    );
    assert_eq!(
        launch.env_overrides.get("DEMO_DRY_RUN").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        launch
            .env_overrides
            .get("DEMO_API_TOKEN")
            .map(String::as_str),
        Some("fake-mcp-secret")
    );

    // Invalid typed config values are rejected.
    for (key, bad) in [
        ("logLevel", "trace"),
        ("maxItems", "not-a-number"),
        ("dryRun", "yes"),
        ("undeclaredKey", "value"),
    ] {
        assert!(
            resolve_mcp_package_launch(
                home.path(),
                spec,
                &BTreeMap::from([(key.into(), bad.into())]),
                Some(&valid_profile),
            )
            .is_err(),
            "expected rejection for {key}={bad}"
        );
    }
}

#[tokio::test]
async fn mcp_switch_diff_reports_plugin_permissions_credential_mapping_and_config_changes() {
    let home = tempfile::tempdir().unwrap();
    let (_entry1, sha1) = write_plugin_entry(home.path(), "demo-plugin", "1.2.3", b"v1");
    let (_entry2, sha2) = write_plugin_entry(home.path(), "demo-plugin", "1.2.4", b"v2");
    let _guard = register_test_trusted_plugins(
        home.path(),
        vec![
            trusted_demo_entry("1.2.3", sha1, "DEMO_API_TOKEN", false, false),
            trusted_demo_entry("1.2.4", sha2, "DEMO_API_TOKEN_V2", true, true),
        ],
    );
    let (origin, _) = serve_catalog(mixed_catalog_index(), mixed_catalog_files()).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (demo, v1, _) = index.version("demo-mcp", Some("1.0.0")).unwrap();
    let (_, v2, _) = index.version("demo-mcp", Some("2.0.0")).unwrap();
    let (_, lock_v1) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        demo,
        v1,
    )
    .await
    .unwrap();
    let (_, lock_v2) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        demo,
        v2,
    )
    .await
    .unwrap();

    let bindings = vec![ConnectorBindingConfigFile {
        agent_id: "agent-a".into(),
        connector_id: "demo-inst".into(),
        tools: vec!["ping".into()],
        events: vec![],
    }];
    let diff = compute_switch_diff(
        home.path(),
        "demo-inst",
        &lock_v1,
        &BTreeMap::new(),
        &lock_v2,
        &BTreeMap::new(),
        &bindings,
    );
    assert_eq!(
        diff.plugin_change,
        Some(PluginChange {
            from: "demo-plugin@1.2.3".into(),
            to: "demo-plugin@1.2.4".into(),
        })
    );
    assert_eq!(
        diff.permissions_change,
        Some(PermissionsChange {
            from: vec!["tools".into()],
            to: vec!["resources".into(), "tools".into()],
            added: vec!["resources".into()],
            removed: vec![],
        })
    );
    let cred_change = diff.credential_slots_change.unwrap();
    assert_eq!(cred_change.added, vec!["secondaryKey".to_owned()]);
    assert!(cred_change.mapping_changed);
    let cfg_change = diff.config_change.unwrap();
    assert_eq!(cfg_change.added, vec!["region".to_owned()]);
    assert_eq!(cfg_change.changed, vec!["logLevel".to_owned()]);
    assert_eq!(
        cfg_change.removed,
        vec!["dryRun".to_owned(), "maxItems".to_owned()]
    );
    assert_eq!(diff.bindings.len(), 1);
    assert_eq!(diff.bindings[0].agent_id, "agent-a");
}

// Stage 5 (#5503): Holon-Home plugin layout, trusted Node launch, and
// required-field enforcement.
// ---------------------------------------------------------------------------

#[test]
fn plugin_entry_layout_is_home_rooted_and_rejects_bad_entry_names() {
    let home = tempfile::tempdir().unwrap();
    let (entry_path, sha) = write_plugin_entry(home.path(), "demo-plugin", "1.2.3", b"layout");
    let entry = trusted_demo_entry("1.2.3", sha, "DEMO_API_TOKEN", false, false);

    // The entry resolves under the effective Holon Home with the fixed
    // plugin subdirectory, plugin id, exact version, and audited entry name.
    let resolved = plugin_entry_path(home.path(), &entry).unwrap();
    let expected = home
        .path()
        .join("mcp-plugins")
        .join("demo-plugin")
        .join("1.2.3")
        .join("plugin.js");
    assert_eq!(resolved, expected);
    assert_eq!(resolved, entry_path);

    // Entry names that are not one safe component are rejected before any
    // path is composed.
    for bad in [
        "",
        "..",
        ".",
        "a/b.js",
        "a\\b.js",
        ".hidden",
        "sub dir.js",
        "plugin#1",
        &"x".repeat(65),
    ] {
        let mut bad_entry = entry.clone();
        bad_entry.entry_file = bad.to_owned();
        assert!(
            plugin_entry_path(home.path(), &bad_entry).is_err(),
            "entry name {bad:?} must be rejected"
        );
    }

    // The plugin id `node` is reserved for the trusted Node runtime file.
    let mut node_entry = entry.clone();
    node_entry.id = "node".into();
    let err =
        super::trusted_plugins::lookup_trusted_plugin(home.path(), "node", "1.2.3").unwrap_err();
    assert!(err.to_string().contains("reserved"), "{err}");
}

#[cfg(unix)]
#[test]
fn plugin_entry_integrity_rejects_symlinks_escapes_and_non_regular_files() {
    let home = tempfile::tempdir().unwrap();
    write_fake_trusted_node(home.path());
    let body = b"entry-bytes";
    let (_, sha) = write_plugin_entry(home.path(), "demo-plugin", "1.2.3", body);
    let entry = trusted_demo_entry("1.2.3", sha, "DEMO_API_TOKEN", false, false);
    let entry_path = plugin_entry_path(home.path(), &entry).unwrap();

    // Symlinked entry file is rejected.
    let outside = home.path().join("outside.js");
    std::fs::write(&outside, body).unwrap();
    std::fs::remove_file(&entry_path).unwrap();
    std::os::unix::fs::symlink(&outside, &entry_path).unwrap();
    let err = verify_local_plugin_integrity(home.path(), &entry).unwrap_err();
    assert!(
        err.to_string().contains("regular non-symlink file"),
        "{err}"
    );

    // Symlinked version directory (link escape) is rejected.
    std::fs::remove_file(&entry_path).unwrap();
    let version_dir = entry_path.parent().unwrap();
    let outside_dir = home.path().join("outside-store");
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::remove_dir(version_dir).unwrap();
    std::os::unix::fs::symlink(&outside_dir, version_dir).unwrap();
    let err = verify_local_plugin_integrity(home.path(), &entry).unwrap_err();
    assert!(err.to_string().contains("non-symlink directory"), "{err}");

    // Non-regular entry file (fifo) is rejected.
    std::fs::remove_file(version_dir).unwrap();
    std::fs::create_dir_all(version_dir).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(&entry_path)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo fixture failed");
    let err = verify_local_plugin_integrity(home.path(), &entry).unwrap_err();
    assert!(
        err.to_string().contains("regular non-symlink file"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn launch_resolution_fails_closed_when_trusted_node_is_missing_or_invalid() {
    let home = tempfile::tempdir().unwrap();
    let (_, sha) = write_plugin_entry(home.path(), "demo-plugin", "1.2.3", b"plugin");
    let entry = trusted_demo_entry("1.2.3", sha, "DEMO_API_TOKEN", false, false);
    let _guard = register_test_trusted_plugin(home.path(), entry);
    let spec = McpPackageSpec {
        transport: "stdio".into(),
        plugin: super::McpPluginRef {
            id: "demo-plugin".into(),
            version: "1.2.3".into(),
        },
        config: vec![super::McpConfigFieldSpec {
            name: "logLevel".into(),
            field_type: McpConfigFieldType::Enum,
            values: vec!["debug".into(), "info".into()],
            default: Some("info".into()),
        }],
        credentials: vec![super::McpCredentialSlotSpec {
            name: "apiToken".into(),
            sensitive: true,
        }],
        permissions: vec![McpPermission::Tools],
    };

    // Missing trusted Node runtime fails closed with provisioning guidance.
    let err = resolve_mcp_package_launch(home.path(), &spec, &BTreeMap::new(), None).unwrap_err();
    assert!(
        err.to_string().contains("trusted Node runtime is missing"),
        "{err}"
    );
    assert!(err.to_string().contains("mcp-plugins"), "{err}");

    // A directory in place of the Node runtime is rejected.
    std::fs::create_dir_all(home.path().join("mcp-plugins").join("node")).unwrap();
    let err = resolve_mcp_package_launch(home.path(), &spec, &BTreeMap::new(), None).unwrap_err();
    assert!(
        err.to_string()
            .contains("regular non-symlink executable file"),
        "{err}"
    );

    // A non-executable Node runtime is rejected.
    std::fs::remove_dir_all(home.path().join("mcp-plugins").join("node")).unwrap();
    let node = write_fake_trusted_node(home.path());
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(&node).unwrap().permissions();
    permissions.set_mode(0o644);
    std::fs::set_permissions(&node, permissions).unwrap();
    let err = resolve_mcp_package_launch(home.path(), &spec, &BTreeMap::new(), None).unwrap_err();
    assert!(err.to_string().contains("not executable"), "{err}");

    // With a valid Node runtime the same call resolves (required credential
    // then becomes the next missing item, proving ordered fail-closed checks).
    let mut permissions = std::fs::metadata(&node).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&node, permissions).unwrap();
    let err = resolve_mcp_package_launch(home.path(), &spec, &BTreeMap::new(), None).unwrap_err();
    assert!(
        err.to_string().contains("credential slot 'apiToken'"),
        "{err}"
    );
    assert_eq!(
        trusted_node_path(home.path()).unwrap(),
        home.path().join("mcp-plugins").join("node")
    );
    assert!(verify_trusted_node(home.path()).is_ok());
}

#[test]
fn required_config_and_credential_fields_cannot_be_bypassed() {
    let home = tempfile::tempdir().unwrap();
    write_fake_trusted_node(home.path());
    let (_, sha) = write_plugin_entry(home.path(), "demo-plugin", "1.2.3", b"plugin");
    let entry = trusted_demo_entry("1.2.3", sha, "DEMO_API_TOKEN", false, false);
    let _guard = register_test_trusted_plugin(home.path(), entry.clone());

    let spec = McpPackageSpec {
        transport: "stdio".into(),
        plugin: super::McpPluginRef {
            id: "demo-plugin".into(),
            version: "1.2.3".into(),
        },
        config: vec![super::McpConfigFieldSpec {
            name: "logLevel".into(),
            field_type: McpConfigFieldType::Enum,
            values: vec!["debug".into(), "info".into()],
            default: Some("info".into()),
        }],
        credentials: vec![super::McpCredentialSlotSpec {
            name: "apiToken".into(),
            sensitive: true,
        }],
        permissions: vec![McpPermission::Tools],
    };
    let valid_profile = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::from([("apiToken".into(), "fake-secret-123".into())]),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };

    // Baseline: declared required config with a default and a bound profile
    // resolves; optional fields may be omitted entirely.
    resolve_mcp_package_launch(home.path(), &spec, &BTreeMap::new(), Some(&valid_profile)).unwrap();

    // Omitting the required config declaration from the manifest is rejected.
    let mut undeclared = spec.clone();
    undeclared.config.clear();
    let err = resolve_mcp_package_launch(
        home.path(),
        &undeclared,
        &BTreeMap::new(),
        Some(&valid_profile),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("must declare required config key 'logLevel'"),
        "{err}"
    );

    // Omitting the required credential slot declaration is rejected.
    let mut no_slot = spec.clone();
    no_slot.credentials.clear();
    let err = resolve_mcp_package_launch(
        home.path(),
        &no_slot,
        &BTreeMap::new(),
        Some(&valid_profile),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("must declare required credential slot 'apiToken'"),
        "{err}"
    );

    // A required config field with no value (no default, no instance value)
    // blocks launch with a message naming the missing field.
    let mut no_default = spec.clone();
    no_default.config[0].default = None;
    let err = resolve_mcp_package_launch(
        home.path(),
        &no_default,
        &BTreeMap::new(),
        Some(&valid_profile),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("required MCP config field 'logLevel'")
            && err.to_string().contains("has no value"),
        "{err}"
    );

    // A missing required credential binding names the slot without leaking
    // the secret value.
    let err = resolve_mcp_package_launch(home.path(), &spec, &BTreeMap::new(), None).unwrap_err();
    assert!(
        err.to_string().contains("credential slot 'apiToken'"),
        "{err}"
    );
    assert!(!err.to_string().contains("fake-secret-123"));

    // An audited env target that collides with a host-neutralized name is
    // rejected so audited data can never ride a capability env name.
    let mut colliding = entry;
    colliding
        .allowed_config
        .get_mut("logLevel")
        .unwrap()
        .env_var = "NODE_OPTIONS".into();
    let _collide_guard = register_test_trusted_plugin(home.path(), colliding);
    let err = resolve_mcp_package_launch(
        home.path(),
        &spec,
        &BTreeMap::from([("logLevel".into(), "info".into())]),
        Some(&valid_profile),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("collides with a host-neutralized"),
        "{err}"
    );
}
