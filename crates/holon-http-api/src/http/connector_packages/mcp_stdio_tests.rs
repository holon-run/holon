//! Stage 5 (#5460 / #5509) HTTP control-plane tests for MCP stdio connector
//! packages: mixed catalog discovery + Billing OpenAPI regression, staged
//! configuration & required/optional validation, secret-free launch preview,
//! explicit launch approval & revocation, HTTP-bound credential rejection,
//! missing runtime tool vs dependency/startup failure diagnostics, upgrade
//! diffs/confirmations/refusal/approval-reset, offline rollback, legacy format
//! fail-closed, and uninstall preserving shared credentials & other instances.

use super::tests::{
    billing_files, lock_origin, request_json, serve_catalog, sha256_hex, test_state, version_entry,
    OriginGuard,
};
use super::*;
use crate::config::{
    credential_store_path, load_persisted_config_at, write_credential_profile_at,
    ConnectorPackageProtocol, CredentialKind, CredentialProfileFile, HttpConnectorAuth,
    HttpCredentialBinding, HttpCredentialField, HttpCredentialHeader,
};
use crate::http::router;
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use tempfile::tempdir;

const MCP_README: &str = "# Demo MCP\n\nIsolated stdio fixture.\n";

fn mcp_v1_manifest(command: &str, args: &[&str]) -> String {
    let args_yaml: String = args
        .iter()
        .map(|arg| format!("  - {}\n", serde_json::to_string(arg).unwrap()))
        .collect();
    format!(
        r#"formatVersion: 1
id: demo-mcp
version: 1.0.0
name: Demo MCP
summary: Isolated stdio MCP fixture.
description: README.md
protocol: mcp
transport: stdio
command: {cmd}
args:
{args_yaml}config:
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
  - name: optionalTag
    type: string
    env: DEMO_OPTIONAL_TAG
    required: false
credentials:
  - name: apiToken
    sensitive: true
    env: DEMO_API_TOKEN
    required: true
  - name: optionalSecret
    sensitive: true
    env: DEMO_OPTIONAL_SECRET
    required: false
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#,
        cmd = serde_json::to_string(command).unwrap(),
    )
}

fn mcp_v2_manifest(command: &str, args: &[&str]) -> String {
    let args_yaml: String = args
        .iter()
        .map(|arg| format!("  - {}\n", serde_json::to_string(arg).unwrap()))
        .collect();
    format!(
        r#"formatVersion: 1
id: demo-mcp
version: 2.0.0
name: Demo MCP
summary: Isolated stdio MCP fixture v2.
description: README.md
protocol: mcp
transport: stdio
command: {cmd}
args:
{args_yaml}config:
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
credentials:
  - name: apiToken
    sensitive: true
    env: DEMO_API_TOKEN_V2
    required: true
permissions:
  - tools
  - resources
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#,
        cmd = serde_json::to_string(command).unwrap(),
    )
}

fn file_entries(files: &[(&str, Vec<u8>)]) -> Vec<Value> {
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

fn mixed_catalog_for(
    cmd_v1: &str,
    args_v1: &[&str],
    cmd_v2: &str,
    args_v2: &[&str],
) -> (Value, Vec<(&'static str, Vec<u8>)>) {
    let m1 = mcp_v1_manifest(cmd_v1, args_v1);
    let m2 = mcp_v2_manifest(cmd_v2, args_v2);
    let mut files = billing_files();
    files.extend([
        ("demo-mcp/1.0.0/connector.yaml", m1.into_bytes()),
        ("demo-mcp/1.0.0/README.md", MCP_README.as_bytes().to_vec()),
        ("demo-mcp/2.0.0/connector.yaml", m2.into_bytes()),
        ("demo-mcp/2.0.0/README.md", MCP_README.as_bytes().to_vec()),
    ]);
    let billing_v1 = &files[0..3];
    let billing_v2 = &files[3..6];
    let mcp_v1 = &files[6..8];
    let mcp_v2 = &files[8..10];
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [
            {
                "id": "billing",
                "name": "Billing",
                "summary": "Example billing service.",
                "protocol": "openapi3",
                "versions": [
                    version_entry("1.0.0", billing_v1),
                    version_entry("2.0.0", billing_v2),
                ],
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
                        "command": cmd_v1,
                        "args": args_v1,
                        "config": [
                            {"name": "workspace", "type": "string", "env": "DEMO_WORKSPACE", "required": true},
                            {"name": "logLevel", "type": "enum", "env": "DEMO_LOG_LEVEL", "required": false, "values": ["debug", "info"], "default": "info"},
                            {"name": "optionalTag", "type": "string", "env": "DEMO_OPTIONAL_TAG", "required": false},
                        ],
                        "credentials": [
                            {"name": "apiToken", "sensitive": true, "env": "DEMO_API_TOKEN", "required": true},
                            {"name": "optionalSecret", "sensitive": true, "env": "DEMO_OPTIONAL_SECRET", "required": false},
                        ],
                        "permissions": ["tools"],
                        "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                        "description": "README.md",
                        "files": file_entries(mcp_v1),
                    },
                    {
                        "version": "2.0.0",
                        "transport": "stdio",
                        "command": cmd_v2,
                        "args": args_v2,
                        "config": [
                            {"name": "workspace", "type": "string", "env": "DEMO_WORKSPACE", "required": true},
                            {"name": "logLevel", "type": "enum", "env": "DEMO_LOG_LEVEL", "required": false, "values": ["debug", "info"], "default": "debug"},
                        ],
                        "credentials": [
                            {"name": "apiToken", "sensitive": true, "env": "DEMO_API_TOKEN_V2", "required": true},
                        ],
                        "permissions": ["tools", "resources"],
                        "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                        "description": "README.md",
                        "files": file_entries(mcp_v2),
                    },
                ],
            },
        ],
    });
    (index, files)
}

#[tokio::test]
async fn mixed_catalog_staged_config_launch_preview_upgrade_approval_reset_offline_rollback_and_uninstall(
) {
    let _origin_lock = lock_origin().await;
    let home = tempdir().unwrap();

    let (index, files) = mixed_catalog_for(
        "npx",
        &["-y", "@holon-run/demo-mcp@1.2.3", "--label=hello world"],
        "npx",
        &["-y", "@holon-run/demo-mcp@1.2.4"],
    );
    let (origin, counter, server_handle) = serve_catalog(index, files).await;
    let _origin_guard = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));

    // 1. Mixed catalog lists both OpenAPI (billing) and MCP (demo-mcp) with exact command & args.
    let (status, catalog) =
        request_json(&app, "GET", "/api/control/connector-packages/catalog", None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    let rows = catalog["connectors"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "billing");
    assert_eq!(rows[0]["protocol"], "openapi3");
    assert_eq!(rows[1]["id"], "demo-mcp");
    assert_eq!(rows[1]["protocol"], "mcp");
    assert_eq!(rows[1]["versions"][0]["command"], "npx");
    assert_eq!(
        rows[1]["versions"][0]["args"],
        json!(["-y", "@holon-run/demo-mcp@1.2.3", "--label=hello world"])
    );
    assert!(rows[1]["versions"][0].get("plugin").is_none());

    // 2. Billing (OpenAPI) installs cleanly from the mixed catalog.
    let (status, installed_billing) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(r#"{"id":"billing","version":"1.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed_billing}");
    assert_eq!(installed_billing["protocol"], "openapi3");

    // 3. MCP v1 installs cleanly (creates no instance, grants nothing, spawns nothing).
    let (status, installed_mcp) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(r#"{"id":"demo-mcp","version":"1.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed_mcp}");
    assert_eq!(installed_mcp["protocol"], "mcp");
    assert_eq!(installed_mcp["mcp"]["command"], "npx");

    // Create one HTTP-bound profile and one non-HTTP-bound MCP profile.
    write_credential_profile_at(
        &credential_store_path(home.path()),
        "http-bound-prof",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([("apiToken".into(), "http-only-secret".into())]),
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
        },
    )
    .unwrap();
    write_credential_profile_at(
        &credential_store_path(home.path()),
        "mcp-shared-prof",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([("apiToken".into(), "fake-mcp-token-secret".into())]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )
    .unwrap();

    // 4. Configuring rejects HTTP-bound profile, raw env, and direct allow_launch: true.
    let (status, err) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "credential_profile": "http-bound-prof",
                "config": {"workspace": "acme"},
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert!(!serde_json::to_string(&err)
        .unwrap()
        .contains("http-only-secret"));

    let (status, err) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "credential_profile": "mcp-shared-prof",
                "config": {"workspace": "acme"},
                "env": {"INJECTED": "nope"},
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    let (status, err) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "credential_profile": "mcp-shared-prof",
                "config": {"workspace": "acme"},
                "allow_launch": true,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    // 5. Staged configuration: partial registration without required config or credential succeeds with allow_launch = false.
    let (status, partial) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{partial}");
    assert_eq!(partial["allow_launch"], false);

    // Launch approval fails closed while required config (`workspace`) is missing.
    let (status, missing_cfg) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_cfg}");
    assert!(
        missing_cfg["error"]
            .as_str()
            .unwrap_or_default()
            .contains("workspace"),
        "{missing_cfg}"
    );

    // Provide required config only (still missing required credential): launch approval still fails closed.
    let (status, partial_with_cfg) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "config": {"workspace": "acme", "logLevel": "debug"},
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{partial_with_cfg}");
    let (status, missing_cred) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_cred}");
    assert!(
        missing_cred["error"]
            .as_str()
            .unwrap_or_default()
            .contains("apiToken"),
        "{missing_cred}"
    );

    // Attach valid credential profile (leaving optional config & optional credential omitted).
    let (status, configured) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "credential_profile": "mcp-shared-prof",
                "config": {"workspace": "acme", "logLevel": "debug"},
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{configured}");
    assert_eq!(configured["allow_launch"], false);

    // 6. Secret-free launch preview via GET /control/connectors/{id} before launch approval.
    let (status, shown) =
        request_json(&app, "GET", "/api/control/connectors/demo-mcp-inst", None).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    let shown_text = serde_json::to_string(&shown).unwrap();
    assert!(!shown_text.contains("fake-mcp-token-secret"));
    let preview = &shown["launch_preview"];
    assert_eq!(preview["source"], "official");
    assert_eq!(preview["package_id"], "demo-mcp");
    assert_eq!(preview["version"], "1.0.0");
    assert_eq!(preview["command"], "npx");
    assert_eq!(
        preview["args"],
        json!(["-y", "@holon-run/demo-mcp@1.2.3", "--label=hello world"])
    );
    assert_eq!(preview["allow_launch"], false);
    assert!(preview["execution_warning"]
        .as_str()
        .unwrap_or_default()
        .contains("network"));
    assert_eq!(preview["credential_mappings"][0]["env"], "DEMO_API_TOKEN");
    assert_eq!(
        preview["credential_mappings"][0]["credential_profile"],
        "mcp-shared-prof"
    );

    // 7. Tampered local package manifest blocks launch approval; restoring allows approval.
    let manifest_path = packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-mcp",
        "1.0.0",
    )
    .join("connector.yaml");
    let original_manifest = fs::read(&manifest_path).unwrap();
    fs::write(&manifest_path, b"corrupted: [yaml").unwrap();
    let (status, err) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    fs::write(&manifest_path, original_manifest).unwrap();

    let (status, approved) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["allow_launch"], true);

    // Bind agent-a with one tool.
    let (status, bound) = request_json(
        &app,
        "PUT",
        "/api/control/agents/agent-a/connectors/demo-mcp-inst/binding",
        Some(r#"{"tools":["ping"],"events":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bound}");

    // 8. Upgrade plan to v2.0.0 shows command/args, permission, credential mapping, config, and binding diffs.
    let (status, plan) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(r#"{"to":"2.0.0","confirm":false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["command_change"]["from_command"], "npx");
    assert_eq!(plan["command_change"]["to_command"], "npx");
    assert_eq!(
        plan["command_change"]["to_args"],
        json!(["-y", "@holon-run/demo-mcp@1.2.4"])
    );
    assert_eq!(plan["permissions_change"]["added"], json!(["resources"]));
    assert_eq!(plan["credential_slots_change"]["mapping_changed"], true);
    assert_eq!(plan["confirmations_required"]["command"], true);
    assert_eq!(
        plan["confirmations_required"]["permissions"],
        json!(["resources", "tools"])
    );
    assert_eq!(plan["confirmations_required"]["credentials"], true);
    assert_eq!(
        plan["confirmations_required"]["bindings"],
        json!(["agent-a"])
    );

    // 9. Incomplete confirmation (wrong args or missing confirmations) fails without installing v2.0.0.
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(
            &json!({
                "to": "2.0.0",
                "confirm": true,
                "confirm_command": "npx",
                "confirm_args": ["-y", "@holon-run/demo-mcp@1.2.3"],
                "confirm_permissions": ["tools", "resources"],
                "confirm_credentials": true,
                "confirm_bindings": ["agent-a"],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert!(!packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-mcp",
        "2.0.0"
    )
    .exists());

    // 10. Confirmed upgrade commits v2.0.0 AND resets allow_launch to false because command/args/mapping changed.
    let confirm_upgrade_body = json!({
        "to": "2.0.0",
        "confirm": true,
        "confirm_command": "npx",
        "confirm_args": ["-y", "@holon-run/demo-mcp@1.2.4"],
        "confirm_permissions": ["tools", "resources"],
        "confirm_credentials": true,
        "confirm_bindings": ["agent-a"],
    })
    .to_string();
    let (status, upgraded) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(&confirm_upgrade_body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{upgraded}");
    assert_eq!(upgraded["committed"], true);
    let persisted = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(matches!(
        &persisted.connectors.instances["demo-mcp-inst"].transport,
        ConnectorTransportConfigFile::Package {
            version,
            protocol: Some(ConnectorPackageProtocol::Mcp),
            allow_launch: false,
            ..
        } if version == "2.0.0"
    ));

    // 11. Shut down catalog origin and verify offline rollback back to v1.0.0 succeeds with 0 hits.
    server_handle.abort();
    let hits_offline = counter.load(Ordering::SeqCst);
    // Revoke agent-a binding before rollback and confirm rollback never revives it.
    let (status, _) = request_json(
        &app,
        "DELETE",
        "/api/control/agents/agent-a/connectors/demo-mcp-inst/binding",
        Some(r#"{"tools":[],"events":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, rolled_back) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/rollback",
        Some(
            &json!({
                "to": "1.0.0",
                "confirm": true,
                "confirm_command": "npx",
                "confirm_args": ["-y", "@holon-run/demo-mcp@1.2.3", "--label=hello world"],
                "confirm_permissions": ["tools"],
                "confirm_credentials": true,
                "confirm_bindings": [],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rolled_back}");
    assert_eq!(rolled_back["committed"], true);
    assert_eq!(counter.load(Ordering::SeqCst), hits_offline);
    let persisted = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(persisted.connectors.bindings.is_empty());

    // 12. Uninstall blocked while referenced; removing instance and uninstalling preserves shared credential & other instances.
    let manual_mcp_tool = home.path().join("other-manual-mcp-tool");
    fs::write(&manual_mcp_tool, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&manual_mcp_tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (status, other_manual) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/other-manual-mcp",
        Some(
            &json!({
                "enabled": true,
                "transport": "stdio",
                "program": manual_mcp_tool.to_str().unwrap(),
                "credential_profile": "mcp-shared-prof",
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other_manual}");
    let (status, in_use) = request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/demo-mcp/1.0.0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{in_use}");
    assert_eq!(in_use["code"], "package_in_use");

    let (status, _) = request_json(
        &app,
        "DELETE",
        "/api/control/connectors/demo-mcp-inst",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, removed) = request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/demo-mcp/1.0.0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    let creds = fs::read_to_string(credential_store_path(home.path())).unwrap();
    assert!(creds.contains("mcp-shared-prof"));
    let persisted = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(persisted
        .connectors
        .instances
        .contains_key("other-manual-mcp"));
}

#[cfg(unix)]
fn write_executable_mcp_fixture(path: &Path, spawn_log: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

SPAWN_LOG = {spawn_log:?}
with open(SPAWN_LOG, "a", encoding="utf-8") as fh:
    fh.write(f"spawn pid={{os.getpid()}} level={{os.environ.get('DEMO_LOG_LEVEL', '')}}\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {{}}
    if method == "server/discover":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "supportedVersions": ["2026-07-28"],
                "capabilities": {{"tools": {{}}, "extensions": {{"io.modelcontextprotocol/events": {{}}}}}},
                "serverInfo": {{"name": "demo-mcp-fixture", "version": "1.2.3"}},
            }},
        }})
    elif method == "initialize":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": "2025-11-25",
                "capabilities": {{"tools": {{}}, "extensions": {{"io.modelcontextprotocol/events": {{}}}}}},
                "serverInfo": {{"name": "demo-mcp-fixture", "version": "1.2.3"}},
            }},
        }})
    elif method in ("notifications/initialized", "notifications/cancelled"):
        continue
    elif method == "tools/list":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "tools": [{{"name": "ping", "inputSchema": {{"type": "object"}}}}],
            }},
        }})
    elif method == "tools/call":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "isError": False,
                "content": [{{"type": "text", "text": "pong"}}],
                "structuredContent": {{
                    "level": os.environ.get("DEMO_LOG_LEVEL", ""),
                    "workspace": os.environ.get("DEMO_WORKSPACE", ""),
                    "argv": sys.argv[1:],
                }},
            }},
        }})
    elif method == "events/list":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "events": [{{"name": "demo.ping", "inputSchema": {{"type": "object"}}, "delivery": ["poll"]}}],
            }},
        }})
    elif method == "events/poll":
        cursor = params.get("cursor")
        events = []
        if cursor is None:
            events = [{{
                "eventId": "ev-1",
                "name": "demo.ping",
                "timestamp": "2026-12-16T18:00:00Z",
                "cursor": "c1",
                "data": {{"ok": True}},
                "_meta": {{"io.holon.inbox": {{"summary": "ping 1", "wakeClass": "record_only"}}}},
            }}]
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{"events": events, "cursor": "c1", "truncated": False}},
        }})
    else:
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {{"code": -32601, "message": f"unknown method {{method}}"}},
        }})
"#,
        spawn_log = spawn_log.display().to_string(),
    );
    fs::write(path, script.as_bytes()).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
fn count_spawn_lines(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

#[cfg(unix)]
#[tokio::test]
async fn revoking_launch_approval_via_config_edit_evicts_pooled_sessions_and_stops_subscription_workers(
) {
    let _origin_lock = lock_origin().await;
    let home = tempdir().unwrap();
    let spawn_log = home.path().join("spawns.log");
    let server_bin = home.path().join("demo-mcp-server.py");
    write_executable_mcp_fixture(&server_bin, &spawn_log);
    let server_bin_str = server_bin.to_str().unwrap();

    let (index, files) = mixed_catalog_for(
        server_bin_str,
        &["--mode=v1", "space & special"],
        server_bin_str,
        &["--mode=v2"],
    );
    let (origin, _counter, server_handle) = serve_catalog(index, files).await;
    let _origin_guard = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let app = router(state.clone());

    write_credential_profile_at(
        &credential_store_path(home.path()),
        "mcp-prof",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([("apiToken".into(), "fake-token".into())]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )
    .unwrap();

    let (status, _) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(r#"{"id":"demo-mcp","version":"1.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "credential_profile": "mcp-prof",
                "config": {"workspace": "acme", "logLevel": "info"},
                "idle_ttl_secs": 300,
                "min_poll_interval_ms": 100,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/agents/default/connectors/demo-mcp-inst/binding",
        Some(
            &json!({
                "tools": ["ping"],
                "events": [{"event_name": "demo.ping", "allowed_delivery": ["poll"]}],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Before approval: instance is hidden from bound list and subscription/tool calls fail closed.
    assert!(state
        .host
        .mcp_list_installations("default")
        .unwrap()
        .items
        .is_empty());
    assert!(state
        .host
        .mcp_add_subscription(
            "default",
            holon_runtime::mcp::McpSubscriptionAddRequest {
                event_name: "demo.ping".into(),
                connector_id: Some("demo-mcp-inst".into()),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert_eq!(count_spawn_lines(&spawn_log), 0);

    // Approve launch, establish both an active pooled tool session and an active poll worker.
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let outcome = state
        .host
        .mcp_call_tool("default", "demo-mcp-inst", "ping", None)
        .await
        .expect("approved MCP tool call succeeds");
    assert_eq!(
        outcome.structured_content,
        Some(json!({
            "level": "info",
            "workspace": "acme",
            "argv": ["--mode=v1", "space & special"],
        }))
    );
    assert_eq!(state.host.mcp_list_sessions().await.len(), 1);

    let sub = state
        .host
        .mcp_add_subscription(
            "default",
            holon_runtime::mcp::McpSubscriptionAddRequest {
                event_name: "demo.ping".into(),
                connector_id: Some("demo-mcp-inst".into()),
                ..Default::default()
            },
        )
        .await
        .expect("approved MCP subscription starts");
    for _ in 0..30 {
        let summary = state
            .host
            .mcp_subscription_status("default", &sub.binding_id)
            .await
            .unwrap();
        if summary.remote_checkpoint.as_deref() == Some("c1") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Editing config revokes launch approval and must immediately evict pooled sessions & stop workers.
    let (status, updated) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "credential_profile": "mcp-prof",
                "config": {"workspace": "acme", "logLevel": "debug"},
                "allow_launch": false,
                "idle_ttl_secs": 300,
                "min_poll_interval_ms": 100,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["allow_launch"], false);

    assert!(
        state.host.mcp_list_sessions().await.is_empty(),
        "pooled sessions must be evicted immediately when config edit revokes launch approval"
    );
    let restart = state
        .host
        .mcp_restart_connector_sessions("demo-mcp-inst")
        .await
        .unwrap();
    assert_eq!(restart.evicted_pooled_sessions, 0);
    assert_eq!(restart.stopped_subscription_workers, 0);
    assert_eq!(restart.restarted_subscription_workers, 0);

    // Subsequent tool and subscription attempts fail closed with zero new launches.
    let spawns_after_revoke = count_spawn_lines(&spawn_log);
    assert!(state
        .host
        .mcp_call_tool("default", "demo-mcp-inst", "ping", None)
        .await
        .is_err());
    assert!(state
        .host
        .mcp_add_subscription(
            "default",
            holon_runtime::mcp::McpSubscriptionAddRequest {
                event_name: "demo.ping".into(),
                connector_id: Some("demo-mcp-inst".into()),
                ..Default::default()
            },
        )
        .await
        .is_err());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        count_spawn_lines(&spawn_log),
        spawns_after_revoke,
        "revoked MCP package must not spawn any new processes"
    );

    state.host.shutdown_mcp_host().await;
    server_handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn revoking_launch_approval_succeeds_when_package_corrupt_or_legacy_and_launch_distinguishes_missing_tool_vs_dependency_failure(
) {
    use std::os::unix::fs::PermissionsExt;

    let _origin_lock = lock_origin().await;
    let home = tempdir().unwrap();
    let spawn_log = home.path().join("spawns.log");
    let server_bin = home.path().join("demo-mcp-server.py");
    write_executable_mcp_fixture(&server_bin, &spawn_log);
    let server_bin_str = server_bin.to_str().unwrap();

    // Also create a failing launcher simulating a package manager failing to fetch a dependency offline.
    let failing_dep_bin = home.path().join("failing-dep-runner.sh");
    fs::write(
        &failing_dep_bin,
        b"#!/bin/sh\necho 'simulated offline dependency fetch failure' >&2\nexit 1\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&failing_dep_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&failing_dep_bin, perms).unwrap();

    let (index, files) = mixed_catalog_for(
        server_bin_str,
        &["--v1"],
        failing_dep_bin.to_str().unwrap(),
        &["--fetch-pinned"],
    );
    let (origin, _counter, server_handle) = serve_catalog(index, files).await;
    let _origin_guard = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let app = router(state.clone());

    write_credential_profile_at(
        &credential_store_path(home.path()),
        "mcp-prof",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([("apiToken".into(), "fake-token-no-leak".into())]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )
    .unwrap();

    let (status, _) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(r#"{"id":"demo-mcp","version":"1.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst",
        Some(
            &json!({
                "enabled": true,
                "transport": "package",
                "source": "official",
                "id": "demo-mcp",
                "version": "1.0.0",
                "credential_profile": "mcp-prof",
                "config": {"workspace": "acme", "logLevel": "info"},
                "idle_ttl_secs": 300,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/agents/default/connectors/demo-mcp-inst/binding",
        Some(r#"{"tools":["ping"],"events":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Approve and establish a pooled session.
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    state
        .host
        .mcp_call_tool("default", "demo-mcp-inst", "ping", None)
        .await
        .unwrap();
    assert_eq!(state.host.mcp_list_sessions().await.len(), 1);

    // Case 1: Corrupted local manifest -> revoke must STILL succeed and evict sessions.
    let pkg_dir = packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-mcp",
        "1.0.0",
    );
    let manifest_path = pkg_dir.join("connector.yaml");
    let lock_path = pkg_dir.join(packages::PACKAGE_LOCK_FILE);
    let original_manifest = fs::read(&manifest_path).unwrap();
    let original_lock = fs::read(&lock_path).unwrap();
    fs::write(&manifest_path, b"corrupted: [yaml").unwrap();

    let (status, revoked) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["allow_launch"], false);
    assert!(state.host.mcp_list_sessions().await.is_empty());

    // Re-approving while corrupted fails closed.
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_ne!(status, StatusCode::OK);

    // Case 2: Restore manifest, re-approve, then replace lock with legacy `plugin` format.
    // Launching must fail closed with reinstall message, show surfaces launch_preview_error,
    // and revoking still succeeds.
    fs::write(&manifest_path, &original_manifest).unwrap();
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let legacy_lock = json!({
        "schema": 1,
        "source": "official",
        "origin": origin,
        "id": "demo-mcp",
        "version": "1.0.0",
        "name": "Demo MCP",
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
        "files": [],
        "installed_at": "2026-12-16T00:00:00Z",
    });
    fs::write(&lock_path, serde_json::to_vec_pretty(&legacy_lock).unwrap()).unwrap();

    let legacy_call_err = state
        .host
        .mcp_call_tool("default", "demo-mcp-inst", "ping", None)
        .await
        .unwrap_err();
    assert!(
        legacy_call_err
            .to_string()
            .contains("legacy MCP package definition")
            && legacy_call_err.to_string().contains("reinstall"),
        "{legacy_call_err}"
    );
    let (status, shown_legacy) =
        request_json(&app, "GET", "/api/control/connectors/demo-mcp-inst", None).await;
    assert_eq!(status, StatusCode::OK, "{shown_legacy}");
    assert!(shown_legacy["launch_preview"].is_null());
    assert!(shown_legacy["launch_preview_error"]
        .as_str()
        .unwrap_or_default()
        .contains("reinstall"));

    let (status, revoked) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");

    // Case 3: Restore valid v1, approve, delete the runtime executable -> missing runtime tool diagnostic.
    fs::write(&lock_path, &original_lock).unwrap();
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    fs::remove_file(&server_bin).unwrap();
    let missing_tool_err = state
        .host
        .mcp_call_tool("default", "demo-mcp-inst", "ping", None)
        .await
        .unwrap_err();
    let missing_msg = missing_tool_err.to_string();
    assert!(
        missing_msg.contains("was not found or is not executable")
            && missing_msg.contains("install the required runtime tool independently"),
        "expected missing runtime tool diagnostic, got: {missing_msg}"
    );
    assert!(!missing_msg.contains("fake-token-no-leak"));

    // Case 4: Upgrade to v2 whose command exists but exits non-zero (simulating dependency fetch / offline cache failure).
    let (status, _) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(
            &json!({
                "to": "2.0.0",
                "confirm": true,
                "confirm_command": failing_dep_bin.to_str().unwrap(),
                "confirm_args": ["--fetch-pinned"],
                "confirm_permissions": ["tools", "resources"],
                "confirm_credentials": true,
                "confirm_bindings": ["default"],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let dep_fail_err = state
        .host
        .mcp_call_tool("default", "demo-mcp-inst", "ping", None)
        .await
        .unwrap_err();
    let dep_msg = dep_fail_err.to_string();
    assert!(
        dep_msg.contains("exited before completing the MCP handshake")
            && dep_msg.contains("dependency fetch failed"),
        "expected dependency/startup failure diagnostic, got: {dep_msg}"
    );
    assert!(!dep_msg.contains("fake-token-no-leak"));
    assert_ne!(missing_msg, dep_msg);

    state.host.shutdown_mcp_host().await;
    server_handle.abort();
}
