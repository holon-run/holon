//! Stage 5 (#5460) HTTP control-plane tests for MCP stdio connector packages:
//! mixed catalog discovery + Billing OpenAPI regression, untrusted plugin
//! rejection, configuration vs explicit launch approval, HTTP-bound credential
//! rejection, upgrade diffs/confirmations/refusal/integrity-failure/stale-state,
//! offline rollback, and uninstall preserving shared credentials & other instances.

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
use holon_runtime::mcp::packages::{
    trusted_plugins::{
        register_test_trusted_plugins, TrustedConfigMapping, TrustedCredentialMapping,
        TrustedPluginEntry,
    },
    McpConfigFieldType, McpPermission,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use tempfile::tempdir;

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
credentials:
  - name: apiToken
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

fn mixed_files() -> Vec<(&'static str, Vec<u8>)> {
    let mut files = billing_files();
    files.extend([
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
    ]);
    files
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

fn mixed_index() -> Value {
    let files = mixed_files();
    let billing_v1 = &files[0..3];
    let billing_v2 = &files[3..6];
    let mcp_v1 = &files[6..8];
    let mcp_v2 = &files[8..10];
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
                "versions": [
                    version_entry("1.0.0", billing_v1),
                    version_entry("2.0.0", billing_v2),
                ],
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
                        "config": [{
                            "name": "logLevel",
                            "type": "enum",
                            "values": ["debug", "info"],
                            "default": "info",
                        }],
                        "credentials": [{"name": "apiToken", "sensitive": true}],
                        "permissions": ["tools"],
                        "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                        "description": "README.md",
                        "files": file_entries(mcp_v1),
                    },
                    {
                        "version": "2.0.0",
                        "transport": "stdio",
                        "plugin": {"id": "demo-plugin", "version": "1.2.4"},
                        "config": [{
                            "name": "logLevel",
                            "type": "enum",
                            "values": ["debug", "info"],
                            "default": "debug",
                        }],
                        "credentials": [{"name": "apiToken", "sensitive": true}],
                        "permissions": ["tools", "resources"],
                        "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                        "description": "README.md",
                        "files": file_entries(mcp_v2),
                    },
                ],
            },
        ],
    })
}

fn demo_plugin_entry(
    version: &str,
    sha: String,
    token_env: &str,
    allow_resources: bool,
) -> TrustedPluginEntry {
    let mut perms = BTreeSet::from([McpPermission::Tools]);
    if allow_resources {
        perms.insert(McpPermission::Resources);
    }
    TrustedPluginEntry {
        id: "demo-plugin".into(),
        version: version.to_owned(),
        entry_file: "plugin.js".into(),
        fixed_args: vec!["--stdio".into()],
        integrity_sha256: sha,
        allowed_config: BTreeMap::from([(
            "logLevel".into(),
            TrustedConfigMapping {
                field_type: McpConfigFieldType::Enum,
                allowed_values: Some(vec!["debug".into(), "info".into()]),
                env_var: "DEMO_LOG_LEVEL".into(),
                required: true,
            },
        )]),
        allowed_credentials: BTreeMap::from([(
            "apiToken".into(),
            TrustedCredentialMapping {
                env_var: token_env.to_owned(),
                required: true,
            },
        )]),
        allowed_permissions: perms,
        install_hint: format!("prepare demo-plugin@{version} locally"),
    }
}

#[tokio::test]
async fn mixed_catalog_discovers_both_protocols_and_installs_billing_and_mcp_lifecycle() {
    let _origin_lock = lock_origin().await;
    let home = tempdir().unwrap();
    // Local trusted layout: Node runtime + two isolated single-file entries.
    let spawn_log = home.path().join("spawns.log");
    let node = write_trusted_node_fixture(home.path(), &spawn_log);
    let (entry_v1, sha_v1) = write_plugin_entry_fixture(home.path(), "1.2.3", b"plugin-v1-bytes");
    let (entry_v2, sha_v2) = write_plugin_entry_fixture(home.path(), "1.2.4", b"plugin-v2-bytes");
    assert_eq!(node, home.path().join("mcp-plugins").join("node"));
    assert_eq!(
        entry_v1,
        home.path()
            .join("mcp-plugins")
            .join("demo-plugin")
            .join("1.2.3")
            .join("plugin.js")
    );

    let (origin, counter, server_handle) = serve_catalog(mixed_index(), mixed_files()).await;
    let _origin_guard = OriginGuard::new(&origin);
    let app = router(test_state(home.path()));

    // 1. Mixed catalog lists both OpenAPI (billing) and MCP (demo-mcp).
    let (status, catalog) =
        request_json(&app, "GET", "/api/control/connector-packages/catalog", None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    let rows = catalog["connectors"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "billing");
    assert_eq!(rows[0]["protocol"], "openapi3");
    assert_eq!(rows[1]["id"], "demo-mcp");
    assert_eq!(rows[1]["protocol"], "mcp");
    assert_eq!(rows[1]["versions"][0]["plugin"]["id"], "demo-plugin");
    assert_eq!(rows[1]["versions"][0]["plugin"]["version"], "1.2.3");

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

    // 3. Untrusted MCP plugin fails closed before installing anything.
    let (status, untrusted_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(r#"{"id":"demo-mcp","version":"1.0.0"}"#),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    assert!(
        untrusted_err["error"]
            .as_str()
            .unwrap_or_default()
            .contains("audited plugin mapping"),
        "{untrusted_err}"
    );

    // Register audited plugins for v1 and v2.
    let _plugin_guard = register_test_trusted_plugins(
        home.path(),
        vec![
            demo_plugin_entry("1.2.3", sha_v1, "DEMO_API_TOKEN", false),
            demo_plugin_entry("1.2.4", sha_v2, "DEMO_API_TOKEN_V2", true),
        ],
    );

    // 4. Trusted MCP v1 installs cleanly (creates no instance, grants nothing).
    let (status, installed_mcp) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(r#"{"id":"demo-mcp","version":"1.0.0"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed_mcp}");
    assert_eq!(installed_mcp["protocol"], "mcp");
    assert_eq!(installed_mcp["mcp"]["plugin"]["version"], "1.2.3");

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

    // 5. Configuring rejects HTTP-bound profile, raw env, and direct allow_launch: true.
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
                "config": {"logLevel": "debug"},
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
                "allow_launch": true,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    // 6. Valid configuration succeeds with allow_launch = false (no subprocess).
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
                "config": {"logLevel": "debug"},
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{configured}");
    assert_eq!(configured["allow_launch"], false);

    // 7. Tampered local binary blocks launch approval; restoring binary allows approval.
    fs::write(&entry_v1, b"tampered-v1").unwrap();
    let (status, err) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert!(
        err["error"]
            .as_str()
            .unwrap_or_default()
            .contains("integrity"),
        "{err}"
    );
    fs::write(&entry_v1, b"plugin-v1-bytes").unwrap();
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

    // 8. Upgrade plan to v2.0.0 shows plugin, permission, credential mapping, config, and binding diffs.
    let (status, plan) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(r#"{"to":"2.0.0","confirm":false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["plugin_change"]["to"], "demo-plugin@1.2.4");
    assert_eq!(plan["permissions_change"]["added"], json!(["resources"]));
    assert_eq!(plan["credential_slots_change"]["mapping_changed"], true);
    assert_eq!(
        plan["confirmations_required"]["plugin"],
        "demo-plugin@1.2.4"
    );
    assert_eq!(
        plan["confirmations_required"]["permissions"],
        json!(["resources", "tools"])
    );
    assert_eq!(plan["confirmations_required"]["credentials"], true);
    assert_eq!(
        plan["confirmations_required"]["bindings"],
        json!(["agent-a"])
    );

    // 9. Refused / incomplete confirmation fails without installing v2.0.0.
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(r#"{"to":"2.0.0","confirm":true,"confirm_plugin":"demo-plugin@1.2.4"}"#),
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

    // 10. Failed integrity on v2 plugin binary blocks commit and preserves v1.0.0.
    fs::write(&entry_v2, b"corrupted-v2").unwrap();
    let confirm_upgrade_body = json!({
        "to": "2.0.0",
        "confirm": true,
        "confirm_plugin": "demo-plugin@1.2.4",
        "confirm_permissions": ["tools", "resources"],
        "confirm_credentials": true,
        "confirm_bindings": ["agent-a"],
    })
    .to_string();
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(&confirm_upgrade_body),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    let persisted = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(matches!(
        &persisted.connectors.instances["demo-mcp-inst"].transport,
        ConnectorTransportConfigFile::Package {
            version,
            protocol: Some(ConnectorPackageProtocol::Mcp),
            allow_launch: true,
            ..
        } if version == "1.0.0"
    ));

    // 11. Restore v2 binary and commit upgrade cleanly.
    fs::write(&entry_v2, b"plugin-v2-bytes").unwrap();
    let (status, upgraded) = request_json(
        &app,
        "POST",
        "/api/control/connectors/demo-mcp-inst/upgrade",
        Some(&confirm_upgrade_body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{upgraded}");
    assert_eq!(upgraded["committed"], true);

    // 12. Shut down catalog origin and verify offline rollback back to v1.0.0 succeeds with 0 hits.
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
                "confirm_plugin": "demo-plugin@1.2.3",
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

    // 13. Uninstall blocked while referenced; removing instance and uninstalling preserves shared credential & other instances.
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/other-manual-mcp",
        Some(r#"{"enabled":true,"transport":"stdio","program":"/bin/true","credential_profile":"mcp-shared-prof"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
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

// Stage 5 (#5460, #5503) real-spawn fixtures: the trusted Node runtime at
// `<home>/mcp-plugins/node` plus self-contained single-file plugin entries
// under `<home>/mcp-plugins/<id>/<version>/plugin.js`.
#[cfg(unix)]
fn write_plugin_entry_fixture(
    home: &std::path::Path,
    version: &str,
    body: &[u8],
) -> (PathBuf, String) {
    let dir = home.join("mcp-plugins").join("demo-plugin").join(version);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.js");
    fs::write(&path, body).unwrap();
    (path, sha256_hex(body))
}

#[cfg(unix)]
fn write_trusted_node_fixture(
    home: &std::path::Path,
    spawn_log: &std::path::Path,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = home.join("mcp-plugins").join("node");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

SPAWN_LOG = {spawn_log:?}
entry = sys.argv[-1]
with open(SPAWN_LOG, "a", encoding="utf-8") as fh:
    fh.write(f"spawn pid={{os.getpid()}} entry={{entry}} level={{os.environ.get('DEMO_LOG_LEVEL', '')}}\n")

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
                "structuredContent": {{"level": os.environ.get("DEMO_LOG_LEVEL", "")}},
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
    fs::write(&path, script.as_bytes()).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

#[cfg(unix)]
fn count_spawn_lines(path: &std::path::Path) -> usize {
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
    let _node = write_trusted_node_fixture(home.path(), &spawn_log);
    let (entry_v1, sha_v1) = write_plugin_entry_fixture(home.path(), "1.2.3", b"demo-plugin-v1");

    let (origin, _counter, server_handle) = serve_catalog(mixed_index(), mixed_files()).await;
    let _origin_guard = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let app = router(state.clone());

    let _plugin_guard = register_test_trusted_plugins(
        home.path(),
        vec![TrustedPluginEntry {
            id: "demo-plugin".into(),
            version: "1.2.3".into(),
            entry_file: "plugin.js".into(),
            fixed_args: vec![],
            integrity_sha256: sha_v1,
            allowed_config: BTreeMap::from([(
                "logLevel".into(),
                TrustedConfigMapping {
                    field_type: McpConfigFieldType::Enum,
                    allowed_values: Some(vec!["debug".into(), "info".into()]),
                    env_var: "DEMO_LOG_LEVEL".into(),
                    required: true,
                },
            )]),
            allowed_credentials: BTreeMap::from([(
                "apiToken".into(),
                TrustedCredentialMapping {
                    env_var: "DEMO_API_TOKEN".into(),
                    required: true,
                },
            )]),
            allowed_permissions: BTreeSet::from([McpPermission::Tools]),
            install_hint: "prepare demo-plugin@1.2.3 locally".into(),
        }],
    );
    assert_eq!(
        entry_v1,
        home.path()
            .join("mcp-plugins")
            .join("demo-plugin")
            .join("1.2.3")
            .join("plugin.js")
    );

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
                "config": {"logLevel": "info"},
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
    assert_eq!(outcome.structured_content, Some(json!({"level": "info"})));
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
    // Wait briefly so the poll worker connects and ingests the first poll batch.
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
                "config": {"logLevel": "debug"},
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

    // Pooled tool session was evicted immediately (did not wait for idle_ttl_secs = 300).
    assert!(
        state.host.mcp_list_sessions().await.is_empty(),
        "pooled sessions must be evicted immediately when config edit revokes launch approval"
    );
    // Subscription worker was already stopped and is not restarted while allow_launch == false.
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
        "revoked MCP package must not spawn any new plugin processes"
    );

    state.host.shutdown_mcp_host().await;
    server_handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn revoking_launch_approval_succeeds_when_package_corrupt_or_plugin_untrusted() {
    let _origin_lock = lock_origin().await;
    let home = tempdir().unwrap();
    let spawn_log = home.path().join("spawns.log");
    let _node = write_trusted_node_fixture(home.path(), &spawn_log);
    let (_entry_v1, sha_v1) = write_plugin_entry_fixture(home.path(), "1.2.3", b"demo-plugin-v1");

    let (origin, _counter, server_handle) = serve_catalog(mixed_index(), mixed_files()).await;
    let _origin_guard = OriginGuard::new(&origin);
    let state = test_state(home.path());
    let app = router(state.clone());

    let plugin_entry = TrustedPluginEntry {
        id: "demo-plugin".into(),
        version: "1.2.3".into(),
        entry_file: "plugin.js".into(),
        fixed_args: vec![],
        integrity_sha256: sha_v1,
        allowed_config: BTreeMap::from([(
            "logLevel".into(),
            TrustedConfigMapping {
                field_type: McpConfigFieldType::Enum,
                allowed_values: Some(vec!["debug".into(), "info".into()]),
                env_var: "DEMO_LOG_LEVEL".into(),
                required: true,
            },
        )]),
        allowed_credentials: BTreeMap::from([(
            "apiToken".into(),
            TrustedCredentialMapping {
                env_var: "DEMO_API_TOKEN".into(),
                required: true,
            },
        )]),
        allowed_permissions: BTreeSet::from([McpPermission::Tools]),
        install_hint: "prepare demo-plugin@1.2.3 locally".into(),
    };
    let plugin_guard = register_test_trusted_plugins(home.path(), vec![plugin_entry.clone()]);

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
                "config": {"logLevel": "info"},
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

    // Case 1: Local package file is corrupted; revoke must STILL succeed and evict sessions.
    let manifest_path = packages::package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-mcp",
        "1.0.0",
    )
    .join("connector.yaml");
    let original_manifest = fs::read(&manifest_path).unwrap();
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
    let persisted = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(matches!(
        &persisted.connectors.instances["demo-mcp-inst"].transport,
        ConnectorTransportConfigFile::Package {
            allow_launch: false,
            ..
        }
    ));
    // Re-approving while corrupted must still fail closed.
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/demo-mcp-inst/launch-approval",
        Some(r#"{"allow_launch":true}"#),
    )
    .await;
    assert_ne!(status, StatusCode::OK);

    // Case 2: Restore manifest, re-approve + open session, then remove plugin from trusted table.
    fs::write(&manifest_path, original_manifest).unwrap();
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

    drop(plugin_guard);

    // Revoke must STILL succeed even though plugin is no longer trusted, and evict active sessions.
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
    let persisted = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(matches!(
        &persisted.connectors.instances["demo-mcp-inst"].transport,
        ConnectorTransportConfigFile::Package {
            allow_launch: false,
            ..
        }
    ));

    state.host.shutdown_mcp_host().await;
    server_handle.abort();
}
