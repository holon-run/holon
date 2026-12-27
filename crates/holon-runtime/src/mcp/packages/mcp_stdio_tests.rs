//! Stage 5 (#5460 / #5509) unit tests: single-array mixed catalog parsing,
//! MCP stdio literal `command` + `args` validation, legacy `plugin` rejection,
//! credential & env isolation, staged required/optional config validation, and
//! pure MCP upgrade/rollback diffs.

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
summary: Isolated stdio MCP fixture.
description: README.md
protocol: mcp
transport: stdio
command: npx
args:
  - -y
  - "@holon-run/demo-mcp@1.2.3"
  - "--label=hello world; a&b: c"
config:
  - name: workspace
    type: string
    env: DEMO_WORKSPACE
    required: true
  - name: logLevel
    type: enum
    env: DEMO_LOG_LEVEL
    required: false
    values:
      - debug
      - info
    default: info
  - name: maxItems
    type: integer
    env: DEMO_MAX_ITEMS
    required: false
    default: "10"
  - name: dryRun
    type: boolean
    env: DEMO_DRY_RUN
    required: false
    default: "false"
  - name: optionalTag
    type: string
    env: DEMO_OPTIONAL_TAG
    required: false
credentials:
  - name: apiToken
    sensitive: true
    env: DEMO_API_TOKEN
    required: true
  - name: optionalNote
    sensitive: true
    env: DEMO_OPTIONAL_NOTE
    required: false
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
summary: Isolated stdio MCP fixture v2.
description: README.md
protocol: mcp
transport: stdio
command: npx
args:
  - -y
  - "@holon-run/demo-mcp@1.2.4"
config:
  - name: workspace
    type: string
    env: DEMO_WORKSPACE
    required: true
  - name: logLevel
    type: enum
    env: DEMO_LOG_LEVEL
    required: false
    values:
      - debug
      - info
    default: debug
  - name: region
    type: string
    env: DEMO_REGION
    required: false
    default: us
credentials:
  - name: apiToken
    sensitive: true
    env: DEMO_API_TOKEN_V2
    required: true
  - name: secondaryKey
    sensitive: true
    env: DEMO_SECONDARY_KEY
    required: true
permissions:
  - tools
  - resources
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#;

const MCP_README: &str = "# Demo MCP\n\nIsolated stdio fixture.\n";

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
                "summary": "Isolated stdio MCP fixture.",
                "protocol": "mcp",
                "versions": [
                    {
                        "version": "1.0.0",
                        "transport": "stdio",
                        "command": "npx",
                        "args": ["-y", "@holon-run/demo-mcp@1.2.3", "--label=hello world; a&b: c"],
                        "config": [
                            {"name": "workspace", "type": "string", "env": "DEMO_WORKSPACE", "required": true},
                            {"name": "logLevel", "type": "enum", "env": "DEMO_LOG_LEVEL", "required": false, "values": ["debug", "info"], "default": "info"},
                            {"name": "maxItems", "type": "integer", "env": "DEMO_MAX_ITEMS", "required": false, "default": "10"},
                            {"name": "dryRun", "type": "boolean", "env": "DEMO_DRY_RUN", "required": false, "default": "false"},
                            {"name": "optionalTag", "type": "string", "env": "DEMO_OPTIONAL_TAG", "required": false},
                        ],
                        "credentials": [
                            {"name": "apiToken", "sensitive": true, "env": "DEMO_API_TOKEN", "required": true},
                            {"name": "optionalNote", "sensitive": true, "env": "DEMO_OPTIONAL_NOTE", "required": false},
                        ],
                        "permissions": ["tools"],
                        "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                        "description": "README.md",
                        "files": file_records(mcp_v1),
                    },
                    {
                        "version": "2.0.0",
                        "transport": "stdio",
                        "command": "npx",
                        "args": ["-y", "@holon-run/demo-mcp@1.2.4"],
                        "config": [
                            {"name": "workspace", "type": "string", "env": "DEMO_WORKSPACE", "required": true},
                            {"name": "logLevel", "type": "enum", "env": "DEMO_LOG_LEVEL", "required": false, "values": ["debug", "info"], "default": "debug"},
                            {"name": "region", "type": "string", "env": "DEMO_REGION", "required": false, "default": "us"},
                        ],
                        "credentials": [
                            {"name": "apiToken", "sensitive": true, "env": "DEMO_API_TOKEN_V2", "required": true},
                            {"name": "secondaryKey", "sensitive": true, "env": "DEMO_SECONDARY_KEY", "required": true},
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
async fn mixed_catalog_parses_both_protocols_and_installs_billing_and_mcp_stdio() {
    let home = tempfile::tempdir().unwrap();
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

    // MCP stdio package installs and verifies without any host plugin trust table or subprocess.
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
    let spec = mcp_lock.mcp.as_ref().unwrap();
    assert_eq!(spec.command, "npx");
    assert_eq!(
        spec.args,
        vec![
            "-y",
            "@holon-run/demo-mcp@1.2.3",
            "--label=hello world; a&b: c",
        ]
    );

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
fn parse_catalog_index_rejects_legacy_plugin_shell_templates_floating_versions_and_reserved_env() {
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

    // 5. Legacy `plugin` MCP entry fails closed with reinstall prompt.
    let mut legacy = mixed_catalog_index();
    let v0 = legacy["connectors"][1]["versions"][0]
        .as_object_mut()
        .unwrap();
    v0.remove("command");
    v0.remove("args");
    v0.insert(
        "plugin".into(),
        json!({"id": "demo-plugin", "version": "1.2.3"}),
    );
    let err = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("legacy MCP package definition")
            && err.to_string().contains("reinstall"),
        "{err}"
    );

    // 6. Forbidden top-level keys are rejected (including `command`/`args` on openapi3 and `env` on mcp).
    for key in ["env", "script", "shell", "npx", "downloadUrl"] {
        let mut idx = mixed_catalog_index();
        idx["connectors"][1]["versions"][0][key] = json!("forbidden");
        let err = parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&idx).unwrap())
            .unwrap_err();
        assert!(
            err.to_string().contains("must not declare command"),
            "{key}: {err}"
        );
    }
    let mut openapi_cmd = mixed_catalog_index();
    openapi_cmd["connectors"][0]["versions"][0]["command"] = json!("echo");
    assert!(parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&openapi_cmd).unwrap()
    )
    .is_err());

    // 7. Shell interpreters, template placeholders, and floating package versions are rejected.
    for shell_cmd in ["sh", "/bin/bash", "zsh", "cmd.exe", "pwsh"] {
        let mut idx = mixed_catalog_index();
        idx["connectors"][1]["versions"][0]["command"] = json!(shell_cmd);
        let err = parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&idx).unwrap())
            .unwrap_err();
        assert!(err.to_string().contains("shell interpreter"), "{err}");
    }

    let mut templated = mixed_catalog_index();
    templated["connectors"][1]["versions"][0]["args"] = json!(["{{apiToken}}"]);
    let err = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&templated).unwrap(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("template placeholders"), "{err}");

    for floating in [
        "@holon-run/demo-mcp",
        "@holon-run/demo-mcp@latest",
        "@holon-run/demo-mcp@^1.2.3",
        "@holon-run/demo-mcp@1.x",
        "@holon-run/demo-mcp@1.2",
    ] {
        let mut idx = mixed_catalog_index();
        idx["connectors"][1]["versions"][0]["args"] = json!(["-y", floating]);
        assert!(
            parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&idx).unwrap())
                .is_err(),
            "floating spec {floating} should be rejected"
        );
    }

    // 8. Reserved or duplicate env targets are rejected (case-insensitively).
    for reserved in [
        "PATH",
        "LD_PRELOAD",
        "NODE_OPTIONS",
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "node_use_env_proxy",
        "HTTP_PROXY",
        "TMPDIR",
    ] {
        let mut idx = mixed_catalog_index();
        idx["connectors"][1]["versions"][0]["config"][0]["env"] = json!(reserved);
        let err = parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&idx).unwrap())
            .unwrap_err();
        assert!(err.to_string().contains("reserved"), "{reserved}: {err}");
    }
    for dup in ["DEMO_API_TOKEN", "demo_api_token"] {
        let mut dup_env = mixed_catalog_index();
        dup_env["connectors"][1]["versions"][0]["config"][0]["env"] = json!(dup);
        let err = parse_catalog_index(
            DEFAULT_CATALOG_ORIGIN,
            &serde_json::to_vec(&dup_env).unwrap(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("duplicate env target"),
            "{dup}: {err}"
        );
    }

    // 9. Non-stdio transport and sensitive: false are rejected.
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

#[test]
fn legacy_plugin_lock_on_disk_fails_closed_with_reinstall_prompt_and_surfaces_in_list_installed() {
    let home = tempfile::tempdir().unwrap();
    let dir = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "legacy-mcp",
        "1.0.0",
    );
    std::fs::create_dir_all(&dir).unwrap();
    let manifest_bytes = b"formatVersion: 1\nid: legacy-mcp\nversion: 1.0.0\nname: Legacy\nsummary: Legacy\nprotocol: mcp\ntransport: stdio\nplugin:\n  id: demo-plugin\n  version: 1.2.3\nrequires:\n  capabilities:\n    - mcp\n    - mcp-stdio\n";
    std::fs::write(dir.join("connector.yaml"), manifest_bytes).unwrap();
    let lock = json!({
        "schema": 1,
        "source": "official",
        "origin": "https://holon.run",
        "id": "legacy-mcp",
        "version": "1.0.0",
        "name": "Legacy",
        "summary": "Legacy",
        "protocol": "mcp",
        "base_url": "",
        "auth_type": "",
        "mcp": {
            "transport": "stdio",
            "plugin": {"id": "demo-plugin", "version": "1.2.3"},
            "permissions": ["tools"]
        },
        "capabilities": ["mcp", "mcp-stdio"],
        "files": [{
            "path": "legacy-mcp/1.0.0/connector.yaml",
            "bytes": manifest_bytes.len(),
            "sha256": sha256_hex(manifest_bytes),
        }],
        "installed_at": "2026-12-16T00:00:00Z",
    });
    std::fs::write(
        dir.join(PACKAGE_LOCK_FILE),
        serde_json::to_vec_pretty(&lock).unwrap(),
    )
    .unwrap();

    let err = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "legacy-mcp",
        "1.0.0",
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("legacy MCP package definition"), "{msg}");
    assert!(msg.contains("reinstall"), "{msg}");

    let installed = list_installed(home.path()).unwrap();
    assert_eq!(installed.len(), 1);
    let lock_error = installed[0].lock_error.as_deref().unwrap_or("");
    assert!(
        lock_error.contains("legacy MCP package definition") && lock_error.contains("reinstall"),
        "{lock_error}"
    );
}

#[test]
fn mcp_credential_isolation_staged_config_required_vs_optional_and_declared_env_only() {
    let index = parse_catalog_index(
        DEFAULT_CATALOG_ORIGIN,
        &serde_json::to_vec(&mixed_catalog_index()).unwrap(),
    )
    .unwrap();
    let (_, demo_v1, _) = index.version("demo-mcp", Some("1.0.0")).unwrap();
    let spec = demo_v1.mcp.as_ref().unwrap();

    // Staged config (require_complete = false) permits omitting required fields/credentials.
    assert!(
        validate_mcp_package_config_and_credentials(spec, &BTreeMap::new(), None, false).is_ok()
    );

    // Launch validation (require_complete = true) rejects missing required config field.
    let err = validate_mcp_package_config_and_credentials(spec, &BTreeMap::new(), None, true)
        .unwrap_err();
    assert!(err.to_string().contains("workspace"), "{err}");

    // Launch validation rejects missing required credential slot even when required config is present.
    let required_cfg = BTreeMap::from([("workspace".into(), "acme".into())]);
    let err =
        validate_mcp_package_config_and_credentials(spec, &required_cfg, None, true).unwrap_err();
    assert!(err.to_string().contains("apiToken"), "{err}");

    // HTTP-bound credential profile MUST be rejected without leaking its secret.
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
    let err = resolve_mcp_package_launch(spec, &required_cfg, Some(&http_bound)).unwrap_err();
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
    assert!(resolve_mcp_package_launch(spec, &required_cfg, Some(&oauth_profile)).is_err());

    // Valid non-HTTP-bound profile with an extra unrelated secret:
    // optional config/credential may be omitted, and unrelated secrets are NEVER injected.
    let valid_profile = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::from([
            ("apiToken".into(), "fake-mcp-secret".into()),
            ("unrelatedSecret".into(), "must-not-leak".into()),
        ]),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    let launch = resolve_mcp_package_launch(
        spec,
        &BTreeMap::from([
            ("workspace".into(), "acme".into()),
            ("logLevel".into(), "debug".into()),
            ("maxItems".into(), "42".into()),
            ("dryRun".into(), "true".into()),
        ]),
        Some(&valid_profile),
    )
    .unwrap();
    assert_eq!(launch.command, "npx");
    assert_eq!(
        launch.args,
        vec![
            "-y",
            "@holon-run/demo-mcp@1.2.3",
            "--label=hello world; a&b: c",
        ]
    );
    assert_eq!(
        launch
            .env_overrides
            .get("DEMO_WORKSPACE")
            .map(String::as_str),
        Some("acme")
    );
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
    assert!(!launch.env_overrides.contains_key("DEMO_OPTIONAL_TAG"));
    assert!(!launch.env_overrides.contains_key("DEMO_OPTIONAL_NOTE"));
    assert!(!launch
        .env_overrides
        .values()
        .any(|val| val.contains("must-not-leak")));

    // Invalid typed config values are rejected even during staged configuration.
    for (key, bad) in [
        ("logLevel", "trace"),
        ("maxItems", "not-a-number"),
        ("dryRun", "yes"),
        ("undeclaredKey", "value"),
    ] {
        assert!(
            validate_mcp_package_config_and_credentials(
                spec,
                &BTreeMap::from([(key.into(), bad.into())]),
                Some(&valid_profile),
                false,
            )
            .is_err(),
            "expected rejection for {key}={bad}"
        );
    }
}

#[tokio::test]
async fn mcp_switch_diff_reports_command_args_permissions_credential_mapping_and_config_changes() {
    let home = tempfile::tempdir().unwrap();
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
        "demo-inst",
        &lock_v1,
        &BTreeMap::new(),
        &lock_v2,
        &BTreeMap::new(),
        &bindings,
    );
    assert_eq!(
        diff.command_change,
        Some(CommandChange {
            from_command: "npx".into(),
            from_args: vec![
                "-y".into(),
                "@holon-run/demo-mcp@1.2.3".into(),
                "--label=hello world; a&b: c".into(),
            ],
            to_command: "npx".into(),
            to_args: vec!["-y".into(), "@holon-run/demo-mcp@1.2.4".into()],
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
    assert_eq!(cred_change.removed, vec!["optionalNote".to_owned()]);
    assert!(cred_change.mapping_changed);
    let cfg_change = diff.config_change.unwrap();
    assert_eq!(cfg_change.added, vec!["region".to_owned()]);
    assert_eq!(cfg_change.changed, vec!["logLevel".to_owned()]);
    assert_eq!(
        cfg_change.removed,
        vec![
            "dryRun".to_owned(),
            "maxItems".to_owned(),
            "optionalTag".to_owned(),
        ]
    );
    assert_eq!(diff.bindings.len(), 1);
    assert_eq!(diff.bindings[0].agent_id, "agent-a");
}

const CHECKED_IN_GITHUB_MANIFEST: &str =
    include_str!("../../../../../connectors/agentinbox-github-mcp/0.2.0/connector.yaml");
const CHECKED_IN_GITHUB_README: &str =
    include_str!("../../../../../connectors/agentinbox-github-mcp/0.2.0/README.md");
const CHECKED_IN_GITHUB_0_3_0_MANIFEST: &str =
    include_str!("../../../../../connectors/agentinbox-github-mcp/0.3.0/connector.yaml");
const CHECKED_IN_GITHUB_0_3_0_README: &str =
    include_str!("../../../../../connectors/agentinbox-github-mcp/0.3.0/README.md");
const CHECKED_IN_EMAIL_MANIFEST: &str =
    include_str!("../../../../../connectors/agentinbox-email-mcp/0.2.0/connector.yaml");
const CHECKED_IN_EMAIL_README: &str =
    include_str!("../../../../../connectors/agentinbox-email-mcp/0.2.0/README.md");

#[tokio::test]
async fn checked_in_github_and_email_official_presets_enforce_schema_config_and_credential_boundaries(
) {
    let files: Vec<(&'static str, Vec<u8>)> = vec![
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
            "agentinbox-github-mcp/0.2.0/connector.yaml",
            CHECKED_IN_GITHUB_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "agentinbox-github-mcp/0.2.0/README.md",
            CHECKED_IN_GITHUB_README.as_bytes().to_vec(),
        ),
        (
            "agentinbox-email-mcp/0.2.0/connector.yaml",
            CHECKED_IN_EMAIL_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "agentinbox-email-mcp/0.2.0/README.md",
            CHECKED_IN_EMAIL_README.as_bytes().to_vec(),
        ),
        (
            "agentinbox-github-mcp/0.3.0/connector.yaml",
            CHECKED_IN_GITHUB_0_3_0_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "agentinbox-github-mcp/0.3.0/README.md",
            CHECKED_IN_GITHUB_0_3_0_README.as_bytes().to_vec(),
        ),
    ];
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [
            {
                "id": "agentinbox-email-mcp",
                "name": "Email MCP",
                "summary": "Official read-only IMAP email MCP server.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.2.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-email@0.2.0"],
                    "config": [
                        {"name": "emailProvider", "type": "enum", "env": "EMAIL_PROVIDER", "required": true, "values": ["imap"], "default": "imap"},
                        {"name": "imapHost", "type": "string", "env": "EMAIL_IMAP_HOST", "required": true},
                        {"name": "imapPort", "type": "integer", "env": "EMAIL_IMAP_PORT", "required": false, "default": "993"},
                        {"name": "mailbox", "type": "string", "env": "EMAIL_MAILBOX", "required": false, "default": "INBOX"},
                    ],
                    "credentials": [
                        {"name": "emailUsername", "sensitive": true, "env": "EMAIL_USERNAME", "required": true},
                        {"name": "emailPassword", "sensitive": true, "env": "EMAIL_PASSWORD", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": file_records(&files[5..7]),
                }],
            },
            {
                "id": "agentinbox-github-mcp",
                "name": "GitHub MCP",
                "summary": "Official GitHub MCP server.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.2.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-github@0.2.0"],
                    "config": [
                        {"name": "githubApiUrl", "type": "string", "env": "GITHUB_API_URL", "required": false, "default": "https://api.github.com"},
                    ],
                    "credentials": [
                        {"name": "githubToken", "sensitive": true, "env": "GITHUB_TOKEN", "required": false},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": file_records(&files[3..5]),
                }, {
                    "version": "0.3.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-github@0.3.0"],
                    "config": [
                        {"name": "githubApiUrl", "type": "string", "env": "GITHUB_API_URL", "required": false, "default": "https://api.github.com"},
                    ],
                    "credentials": [
                        {"name": "githubToken", "sensitive": true, "env": "GITHUB_TOKEN", "required": false},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": file_records(&files[7..9]),
                }],
            },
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
                    "files": file_records(&files[0..3]),
                    "operations": [{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}],
                }],
            },
        ],
    });

    let home = tempfile::tempdir().unwrap();
    let (origin, _) = serve_catalog(index, files).await;
    let http = catalog_http_client().unwrap();
    let parsed = fetch_catalog_index(&http, &origin).await.unwrap();

    // Install both checked-in MCP presets and verify manifest-vs-lock integrity.
    let (gh_entry, gh_v, _) = parsed
        .version("agentinbox-github-mcp", Some("0.2.0"))
        .unwrap();
    let (_, gh_lock) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        gh_entry,
        gh_v,
    )
    .await
    .unwrap();
    let gh_loaded = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "agentinbox-github-mcp",
        "0.2.0",
    )
    .unwrap();
    let gh_spec = gh_loaded.lock.mcp_spec().unwrap();
    assert_eq!(gh_lock.version, "0.2.0");
    assert_eq!(gh_spec.command, "npx");
    assert_eq!(
        gh_spec.args,
        vec!["-y", "@holon-run/agentinbox-plugin-github@0.2.0"]
    );
    // 0.3.0 is the latest release; the pinned 0.2.0 above stays installable.
    let (gh3_entry, gh3_v, gh3_is_latest) = parsed.version("agentinbox-github-mcp", None).unwrap();
    assert!(gh3_is_latest);
    assert_eq!(gh3_v.version, "0.3.0");
    assert_eq!(
        gh3_v.mcp.as_ref().unwrap().args,
        vec!["-y", "@holon-run/agentinbox-plugin-github@0.3.0"]
    );
    let (_, gh3_lock) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        gh3_entry,
        gh3_v,
    )
    .await
    .unwrap();
    assert_eq!(gh3_lock.version, "0.3.0");
    let gh3_spec = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "agentinbox-github-mcp",
        "0.3.0",
    )
    .unwrap()
    .lock
    .mcp_spec()
    .unwrap()
    .clone();
    // Only the package pin changes between 0.2.0 and 0.3.0: config, credential,
    // and permission boundaries stay as released in 0.2.0.
    let mut gh2_spec = gh_spec.clone();
    let mut gh3_spec_without_args = gh3_spec;
    gh2_spec.args.clear();
    gh3_spec_without_args.args.clear();
    assert_eq!(gh2_spec, gh3_spec_without_args);
    assert_eq!(gh_v.capabilities, gh3_v.capabilities);

    // GitHub: optional credential allows anonymous public launch with default API URL.
    let gh_anon = resolve_mcp_package_launch(gh_spec, &BTreeMap::new(), None).unwrap();
    assert_eq!(
        gh_anon
            .env_overrides
            .get("GITHUB_API_URL")
            .map(String::as_str),
        Some("https://api.github.com")
    );
    assert!(!gh_anon.env_overrides.contains_key("GITHUB_TOKEN"));

    // GitHub: bearer_token profile and custom githubApiUrl override map cleanly.
    let gh_bearer = CredentialProfileFile {
        kind: CredentialKind::BearerToken,
        material: "fake-github-token-5461".into(),
        username: None,
        password: None,
        fields: BTreeMap::new(),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    let gh_auth = resolve_mcp_package_launch(
        gh_spec,
        &BTreeMap::from([("githubApiUrl".into(), "http://127.0.0.1:4100".into())]),
        Some(&gh_bearer),
    )
    .unwrap();
    assert_eq!(
        gh_auth
            .env_overrides
            .get("GITHUB_API_URL")
            .map(String::as_str),
        Some("http://127.0.0.1:4100")
    );
    assert_eq!(
        gh_auth
            .env_overrides
            .get("GITHUB_TOKEN")
            .map(String::as_str),
        Some("fake-github-token-5461")
    );

    // Install Email preset.
    let (email_entry, email_v, _) = parsed
        .version("agentinbox-email-mcp", Some("0.2.0"))
        .unwrap();
    install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        email_entry,
        email_v,
    )
    .await
    .unwrap();
    let email_loaded = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "agentinbox-email-mcp",
        "0.2.0",
    )
    .unwrap();
    let email_spec = email_loaded.lock.mcp_spec().unwrap();
    assert_eq!(email_spec.command, "npx");
    assert_eq!(
        email_spec.args,
        vec!["-y", "@holon-run/agentinbox-plugin-email@0.2.0"]
    );

    // Email: missing required imapHost allowed when staged (require_complete = false)
    // and rejected when complete validation runs.
    assert!(
        validate_mcp_package_config_and_credentials(email_spec, &BTreeMap::new(), None, false)
            .is_ok()
    );
    let missing_host =
        validate_mcp_package_config_and_credentials(email_spec, &BTreeMap::new(), None, true)
            .unwrap_err();
    assert!(
        missing_host.to_string().contains("imapHost"),
        "{missing_host}"
    );

    // Email: strictly IMAP-only; non-IMAP providers and all outbound keys are rejected.
    for (key, bad_val) in [
        ("emailProvider", "jmap"),
        ("emailProvider", "gmail"),
        ("emailProvider", "graph"),
        ("emailProvider", "smtp"),
        ("emailOutboundEnabled", "true"),
        ("smtpHost", "smtp.example.test"),
        ("smtpPort", "465"),
        ("smtpFrom", "sender@example.test"),
        ("jmapSubmit", "true"),
        ("jmapEndpoint", "https://jmap.example.test/session"),
        ("outboundPolicy", r#"{"tools":["send_text"]}"#),
    ] {
        assert!(
            validate_mcp_package_config_and_credentials(
                email_spec,
                &BTreeMap::from([(key.into(), bad_val.into())]),
                None,
                false,
            )
            .is_err(),
            "expected Email preset to reject {key}={bad_val}"
        );
    }

    let valid_email_cfg = BTreeMap::from([("imapHost".into(), "imap.example.test".into())]);

    // Email: MUST NOT implicitly read Basic auth (profile.username / profile.password).
    let basic_profile = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: Some("legacy-basic-user".into()),
        password: Some("legacy-basic-pass".into()),
        fields: BTreeMap::new(),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    let basic_err =
        resolve_mcp_package_launch(email_spec, &valid_email_cfg, Some(&basic_profile)).unwrap_err();
    assert!(
        basic_err.to_string().contains("emailUsername"),
        "expected basic profile to fail closed on emailUsername slot: {basic_err}"
    );
    assert!(!basic_err.to_string().contains("legacy-basic-pass"));

    // Email: MUST reject fields.username / fields.password (requires emailUsername / emailPassword).
    let wrong_field_names = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::from([
            ("username".into(), "wrong-slot-user".into()),
            ("password".into(), "wrong-slot-pass".into()),
        ]),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    assert!(
        resolve_mcp_package_launch(email_spec, &valid_email_cfg, Some(&wrong_field_names)).is_err()
    );

    // Email: fields.emailUsername + fields.emailPassword resolves strictly read-only IMAP env.
    let valid_email_profile = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::from([
            ("emailUsername".into(), "reader@example.test".into()),
            ("emailPassword".into(), "fake-imap-pass-5461".into()),
            ("unrelatedSecret".into(), "must-not-inject".into()),
        ]),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    let email_launch =
        resolve_mcp_package_launch(email_spec, &valid_email_cfg, Some(&valid_email_profile))
            .unwrap();
    assert_eq!(
        email_launch
            .env_overrides
            .get("EMAIL_PROVIDER")
            .map(String::as_str),
        Some("imap")
    );
    assert_eq!(
        email_launch
            .env_overrides
            .get("EMAIL_IMAP_HOST")
            .map(String::as_str),
        Some("imap.example.test")
    );
    assert_eq!(
        email_launch
            .env_overrides
            .get("EMAIL_IMAP_PORT")
            .map(String::as_str),
        Some("993")
    );
    assert_eq!(
        email_launch
            .env_overrides
            .get("EMAIL_MAILBOX")
            .map(String::as_str),
        Some("INBOX")
    );
    assert_eq!(
        email_launch
            .env_overrides
            .get("EMAIL_USERNAME")
            .map(String::as_str),
        Some("reader@example.test")
    );
    assert_eq!(
        email_launch
            .env_overrides
            .get("EMAIL_PASSWORD")
            .map(String::as_str),
        Some("fake-imap-pass-5461")
    );
    assert_eq!(email_launch.env_overrides.len(), 6);
    assert!(!email_launch
        .env_overrides
        .keys()
        .any(|key| key.contains("SMTP") || key.contains("OUTBOUND") || key.contains("JMAP")));
    assert!(!email_launch
        .env_overrides
        .values()
        .any(|val| val.contains("must-not-inject")));
}

const CHECKED_IN_TELEGRAM_MANIFEST: &str =
    include_str!("../../../../../connectors/agentinbox-telegram-mcp/0.2.0/connector.yaml");
const CHECKED_IN_TELEGRAM_README: &str =
    include_str!("../../../../../connectors/agentinbox-telegram-mcp/0.2.0/README.md");
const CHECKED_IN_FEISHU_MANIFEST: &str =
    include_str!("../../../../../connectors/agentinbox-feishu-mcp/0.2.0/connector.yaml");
const CHECKED_IN_FEISHU_README: &str =
    include_str!("../../../../../connectors/agentinbox-feishu-mcp/0.2.0/README.md");
const CHECKED_IN_TELEGRAM_0_3_0_MANIFEST: &str =
    include_str!("../../../../../connectors/agentinbox-telegram-mcp/0.3.0/connector.yaml");
const CHECKED_IN_TELEGRAM_0_3_0_README: &str =
    include_str!("../../../../../connectors/agentinbox-telegram-mcp/0.3.0/README.md");
const CHECKED_IN_FEISHU_0_3_0_MANIFEST: &str =
    include_str!("../../../../../connectors/agentinbox-feishu-mcp/0.3.0/connector.yaml");
const CHECKED_IN_FEISHU_0_3_0_README: &str =
    include_str!("../../../../../connectors/agentinbox-feishu-mcp/0.3.0/README.md");

#[tokio::test]
async fn checked_in_telegram_and_feishu_official_presets_enforce_schema_config_and_credential_boundaries(
) {
    let files: Vec<(&'static str, Vec<u8>)> = vec![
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
            "agentinbox-telegram-mcp/0.2.0/connector.yaml",
            CHECKED_IN_TELEGRAM_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "agentinbox-telegram-mcp/0.2.0/README.md",
            CHECKED_IN_TELEGRAM_README.as_bytes().to_vec(),
        ),
        (
            "agentinbox-feishu-mcp/0.2.0/connector.yaml",
            CHECKED_IN_FEISHU_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "agentinbox-feishu-mcp/0.2.0/README.md",
            CHECKED_IN_FEISHU_README.as_bytes().to_vec(),
        ),
        (
            "agentinbox-telegram-mcp/0.3.0/connector.yaml",
            CHECKED_IN_TELEGRAM_0_3_0_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "agentinbox-telegram-mcp/0.3.0/README.md",
            CHECKED_IN_TELEGRAM_0_3_0_README.as_bytes().to_vec(),
        ),
        (
            "agentinbox-feishu-mcp/0.3.0/connector.yaml",
            CHECKED_IN_FEISHU_0_3_0_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "agentinbox-feishu-mcp/0.3.0/README.md",
            CHECKED_IN_FEISHU_0_3_0_README.as_bytes().to_vec(),
        ),
    ];
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [
            {
                "id": "agentinbox-feishu-mcp",
                "name": "Feishu / Lark MCP",
                "summary": "Official Feishu / Lark MCP server.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.2.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-feishu@0.2.0"],
                    "config": [
                        {
                            "name": "feishuApiBase",
                            "type": "enum",
                            "env": "FEISHU_API_BASE",
                            "required": true,
                            "values": [
                                "https://open.feishu.cn/open-apis",
                                "https://open.larksuite.com/open-apis",
                            ],
                            "default": "https://open.feishu.cn/open-apis",
                        },
                    ],
                    "credentials": [
                        {"name": "app_id", "sensitive": true, "env": "FEISHU_APP_ID", "required": true},
                        {"name": "app_secret", "sensitive": true, "env": "FEISHU_APP_SECRET", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": file_records(&files[5..7]),
                }, {
                    "version": "0.3.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-feishu@0.3.0"],
                    "config": [
                        {
                            "name": "feishuApiBase",
                            "type": "enum",
                            "env": "FEISHU_API_BASE",
                            "required": true,
                            "values": [
                                "https://open.feishu.cn/open-apis",
                                "https://open.larksuite.com/open-apis",
                            ],
                            "default": "https://open.feishu.cn/open-apis",
                        },
                    ],
                    "credentials": [
                        {"name": "app_id", "sensitive": true, "env": "FEISHU_APP_ID", "required": true},
                        {"name": "app_secret", "sensitive": true, "env": "FEISHU_APP_SECRET", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": file_records(&files[9..11]),
                }],
            },
            {
                "id": "agentinbox-telegram-mcp",
                "name": "Telegram Bot MCP",
                "summary": "Official Telegram Bot MCP server.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.2.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"],
                    "config": [
                        {
                            "name": "telegramApiBase",
                            "type": "string",
                            "env": "TELEGRAM_API_BASE",
                            "required": false,
                            "default": "https://api.telegram.org",
                        },
                    ],
                    "credentials": [
                        {"name": "botToken", "sensitive": true, "env": "TELEGRAM_BOT_TOKEN", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": file_records(&files[3..5]),
                }, {
                    "version": "0.3.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-telegram@0.3.0"],
                    "config": [
                        {
                            "name": "telegramApiBase",
                            "type": "string",
                            "env": "TELEGRAM_API_BASE",
                            "required": false,
                            "default": "https://api.telegram.org",
                        },
                    ],
                    "credentials": [
                        {"name": "botToken", "sensitive": true, "env": "TELEGRAM_BOT_TOKEN", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": file_records(&files[7..9]),
                }],
            },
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
                    "files": file_records(&files[0..3]),
                    "operations": [{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}],
                }],
            },
        ],
    });

    let home = tempfile::tempdir().unwrap();
    let (origin, _) = serve_catalog(index, files).await;
    let http = catalog_http_client().unwrap();
    let parsed = fetch_catalog_index(&http, &origin).await.unwrap();

    // Telegram install & validation.
    let (tg_entry, tg_v, _) = parsed
        .version("agentinbox-telegram-mcp", Some("0.2.0"))
        .unwrap();
    install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        tg_entry,
        tg_v,
    )
    .await
    .unwrap();
    let tg_loaded = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "agentinbox-telegram-mcp",
        "0.2.0",
    )
    .unwrap();
    let tg_spec = tg_loaded.lock.mcp_spec().unwrap();
    assert_eq!(tg_spec.command, "npx");
    assert_eq!(
        tg_spec.args,
        vec!["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"]
    );
    // 0.3.0 is the latest release; the pinned 0.2.0 above stays installable.
    let (tg3_entry, tg3_v, tg3_is_latest) =
        parsed.version("agentinbox-telegram-mcp", None).unwrap();
    assert!(tg3_is_latest);
    assert_eq!(tg3_v.version, "0.3.0");
    assert_eq!(
        tg3_v.mcp.as_ref().unwrap().args,
        vec!["-y", "@holon-run/agentinbox-plugin-telegram@0.3.0"]
    );
    install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        tg3_entry,
        tg3_v,
    )
    .await
    .unwrap();
    let tg3_spec = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "agentinbox-telegram-mcp",
        "0.3.0",
    )
    .unwrap()
    .lock
    .mcp_spec()
    .unwrap()
    .clone();
    // Only the package pin changes between 0.2.0 and 0.3.0: config, credential,
    // and permission boundaries stay as released in 0.2.0.
    let mut tg2_spec = tg_spec.clone();
    let mut tg3_spec_without_args = tg3_spec;
    tg2_spec.args.clear();
    tg3_spec_without_args.args.clear();
    assert_eq!(tg2_spec, tg3_spec_without_args);
    assert_eq!(tg_v.capabilities, tg3_v.capabilities);
    assert!(
        validate_mcp_package_config_and_credentials(tg_spec, &BTreeMap::new(), None, false).is_ok()
    );
    let missing_bot =
        validate_mcp_package_config_and_credentials(tg_spec, &BTreeMap::new(), None, true)
            .unwrap_err();
    assert!(
        missing_bot.to_string().contains("botToken"),
        "{missing_bot}"
    );

    let tg_profile = CredentialProfileFile {
        kind: CredentialKind::BearerToken,
        material: "123456:fake-tg-token-5461".into(),
        username: None,
        password: None,
        fields: BTreeMap::new(),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    let tg_launch = resolve_mcp_package_launch(
        tg_spec,
        &BTreeMap::from([("telegramApiBase".into(), "http://127.0.0.1:4200".into())]),
        Some(&tg_profile),
    )
    .unwrap();
    assert_eq!(
        tg_launch
            .env_overrides
            .get("TELEGRAM_BOT_TOKEN")
            .map(String::as_str),
        Some("123456:fake-tg-token-5461")
    );
    assert_eq!(
        tg_launch
            .env_overrides
            .get("TELEGRAM_API_BASE")
            .map(String::as_str),
        Some("http://127.0.0.1:4200")
    );

    // Feishu install & strict two-region enum validation.
    let (fs_entry, fs_v, _) = parsed
        .version("agentinbox-feishu-mcp", Some("0.2.0"))
        .unwrap();
    install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        fs_entry,
        fs_v,
    )
    .await
    .unwrap();
    let fs_loaded = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "agentinbox-feishu-mcp",
        "0.2.0",
    )
    .unwrap();
    let fs_spec = fs_loaded.lock.mcp_spec().unwrap();
    assert_eq!(fs_spec.command, "npx");
    assert_eq!(
        fs_spec.args,
        vec!["-y", "@holon-run/agentinbox-plugin-feishu@0.2.0"]
    );
    // 0.3.0 is the latest release; the pinned 0.2.0 above stays installable.
    let (fs3_entry, fs3_v, fs3_is_latest) = parsed.version("agentinbox-feishu-mcp", None).unwrap();
    assert!(fs3_is_latest);
    assert_eq!(fs3_v.version, "0.3.0");
    assert_eq!(
        fs3_v.mcp.as_ref().unwrap().args,
        vec!["-y", "@holon-run/agentinbox-plugin-feishu@0.3.0"]
    );
    install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        fs3_entry,
        fs3_v,
    )
    .await
    .unwrap();
    let fs3_spec = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "agentinbox-feishu-mcp",
        "0.3.0",
    )
    .unwrap()
    .lock
    .mcp_spec()
    .unwrap()
    .clone();
    // Only the package pin changes between 0.2.0 and 0.3.0: config, credential,
    // and permission boundaries stay as released in 0.2.0.
    let mut fs2_spec = fs_spec.clone();
    let mut fs3_spec_without_args = fs3_spec;
    fs2_spec.args.clear();
    fs3_spec_without_args.args.clear();
    assert_eq!(fs2_spec, fs3_spec_without_args);
    assert_eq!(fs_v.capabilities, fs3_v.capabilities);

    for bad_base in [
        "http://127.0.0.1:9999/open-apis",
        "https://evil.example/open-apis",
        "https://open.feishu.cn/open-apis/",
    ] {
        assert!(
            validate_mcp_package_config_and_credentials(
                fs_spec,
                &BTreeMap::from([("feishuApiBase".into(), bad_base.into())]),
                None,
                false,
            )
            .is_err(),
            "expected Feishu enum to reject {bad_base}"
        );
    }

    let fs_profile = CredentialProfileFile {
        kind: CredentialKind::ApiKey,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::from([
            ("app_id".into(), "cli_fake_5461".into()),
            ("app_secret".into(), "fake-feishu-secret-5461".into()),
        ]),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: None,
    };
    let fs_default =
        resolve_mcp_package_launch(fs_spec, &BTreeMap::new(), Some(&fs_profile)).unwrap();
    assert_eq!(
        fs_default
            .env_overrides
            .get("FEISHU_API_BASE")
            .map(String::as_str),
        Some("https://open.feishu.cn/open-apis")
    );
    assert_eq!(
        fs_default
            .env_overrides
            .get("FEISHU_APP_ID")
            .map(String::as_str),
        Some("cli_fake_5461")
    );
    assert_eq!(
        fs_default
            .env_overrides
            .get("FEISHU_APP_SECRET")
            .map(String::as_str),
        Some("fake-feishu-secret-5461")
    );
    let fs_lark = resolve_mcp_package_launch(
        fs_spec,
        &BTreeMap::from([(
            "feishuApiBase".into(),
            "https://open.larksuite.com/open-apis".into(),
        )]),
        Some(&fs_profile),
    )
    .unwrap();
    assert_eq!(
        fs_lark
            .env_overrides
            .get("FEISHU_API_BASE")
            .map(String::as_str),
        Some("https://open.larksuite.com/open-apis")
    );

    // Confirm Registry MCP stdio packages opt into StdioEnvMode::Clean while manual stdio stays Inherit.
    use crate::mcp::credentials::build_connect_options;
    use holon_config::{
        credential_store_path, write_credential_profile_at, ConnectorInstanceConfigFile,
        ConnectorPackageProtocol, ConnectorTransportConfigFile,
    };
    write_credential_profile_at(&credential_store_path(home.path()), "tg-cred", tg_profile)
        .unwrap();
    let lock = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let pkg_instance = ConnectorInstanceConfigFile {
        transport: ConnectorTransportConfigFile::Package {
            source: ConnectorPackageSource::Official,
            id: "agentinbox-telegram-mcp".into(),
            version: "0.2.0".into(),
            protocol: Some(ConnectorPackageProtocol::Mcp),
            mcp_transport: None,
            config: BTreeMap::new(),
            allow_launch: true,
        },
        enabled: true,
        description: None,
        credential_profile: Some("tg-cred".into()),
        env: BTreeMap::new(),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };
    let pkg_opts = build_connect_options(home.path(), "tg-pkg", &pkg_instance, lock.clone())
        .await
        .unwrap();
    assert_eq!(pkg_opts.stdio_env, uxc_mcp::StdioEnvMode::Clean);

    let manual_instance = ConnectorInstanceConfigFile {
        transport: ConnectorTransportConfigFile::Stdio {
            program: "npx".into(),
            args: vec![
                "-y".into(),
                "@holon-run/agentinbox-plugin-telegram@0.2.0".into(),
            ],
        },
        enabled: true,
        description: None,
        credential_profile: Some("tg-cred".into()),
        env: BTreeMap::from([("TELEGRAM_BOT_TOKEN".into(), "{{secret}}".into())]),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };
    let manual_opts = build_connect_options(home.path(), "tg-manual", &manual_instance, lock)
        .await
        .unwrap();
    assert_eq!(manual_opts.stdio_env, uxc_mcp::StdioEnvMode::Inherit);
}
