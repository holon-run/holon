//! Issue #5790 HTTP control-plane tests for Remote MCP (`streamable_http`),
//! GraphQL, JSON-RPC, and forward-compatible catalog consumption:
//! - Mixed 5-protocol + future unknown entries catalog discovery, id filter,
//!   all-unknown `upgrade_notice`, and explicit zero-download install rejection.
//! - Instance registration boundaries (`allow_launch` & `launch-approval`
//!   forbidden on Remote MCP / GraphQL / JSON-RPC; HTTP-bound credential profile
//!   rejected on Remote MCP; protocol/transport verification against lock).
//! - Upgrade preview & commit confirmations (`tools_unknown` + `confirm_bindings`
//!   for Remote MCP & GraphQL; `schema_change` + `allow_operations` for JSON-RPC),
//!   atomic refusal on missing confirmation, offline rollback, and uninstall
//!   preserving shared credential profiles.

use super::tests::{
    billing_files, lock_origin, request_json as raw_request_json, serve_catalog, sha256_hex,
    test_state, version_entry, OriginGuard,
};
use super::*;
use crate::config::{
    credential_store_path, load_persisted_config_at, write_credential_profile_at, CredentialKind,
    CredentialProfileFile, HttpConnectorAuth, HttpCredentialBinding, HttpCredentialField,
    HttpCredentialHeader,
};
use crate::http::router;
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use tempfile::tempdir;

async fn request_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let serialized = body.map(|value| value.to_string());
    raw_request_json(app, method, uri, serialized.as_deref()).await
}

const REMOTE_MCP_V1_MANIFEST: &str = r#"formatVersion: 1
id: demo-remote-mcp
version: 1.0.0
name: Demo Remote MCP
summary: Isolated Streamable HTTP MCP fixture.
description: README.md
protocol: mcp
transport: streamable_http
baseUrl: https://mcp.example.com/v1/mcp
auth:
  type: bearer
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-streamable-http
"#;

const REMOTE_MCP_V2_MANIFEST: &str = r#"formatVersion: 1
id: demo-remote-mcp
version: 2.0.0
name: Demo Remote MCP
summary: Isolated Streamable HTTP MCP fixture v2.
description: README.md
protocol: mcp
transport: streamable_http
baseUrl: https://mcp.example.com/v2/mcp
auth:
  type: none
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-streamable-http
"#;

const GRAPHQL_V1_MANIFEST: &str = r#"formatVersion: 1
id: demo-graphql
version: 1.0.0
name: Demo GraphQL
summary: Isolated GraphQL fixture.
description: README.md
protocol: graphql
baseUrl: https://api.example.com/v1/graphql
auth:
  type: bearer
requires:
  capabilities:
    - http
    - graphql
"#;

const GRAPHQL_V2_MANIFEST: &str = r#"formatVersion: 1
id: demo-graphql
version: 2.0.0
name: Demo GraphQL
summary: Isolated GraphQL fixture v2.
description: README.md
protocol: graphql
baseUrl: https://api.example.com/v2/graphql
auth:
  type: none
requires:
  capabilities:
    - http
    - graphql
"#;

const JSONRPC_V1_MANIFEST: &str = r#"formatVersion: 1
id: demo-jsonrpc
version: 1.0.0
name: Demo JSON-RPC
summary: Isolated JSON-RPC fixture.
description: README.md
protocol: jsonrpc
baseUrl: https://rpc.example.com/v1/rpc
apiSchema: openrpc.json
auth:
  type: none
requires:
  capabilities:
    - http
    - jsonrpc
"#;

const JSONRPC_V2_MANIFEST: &str = r#"formatVersion: 1
id: demo-jsonrpc
version: 2.0.0
name: Demo JSON-RPC
summary: Isolated JSON-RPC fixture v2.
description: README.md
protocol: jsonrpc
baseUrl: https://rpc.example.com/v2/rpc
apiSchema: openrpc.json
auth:
  type: bearer
requires:
  capabilities:
    - http
    - jsonrpc
"#;

const OPENRPC_V1: &str = r#"{
  "openrpc": "1.2.6",
  "info": { "title": "Demo RPC", "version": "1.0.0" },
  "servers": [{ "name": "v1", "url": "https://rpc.example.com/v1/rpc" }],
  "methods": [
    {
      "name": "math.add",
      "summary": "Add two integers",
      "params": [
        { "name": "a", "required": true, "schema": { "type": "integer" } },
        { "name": "b", "required": true, "schema": { "type": "integer" } }
      ],
      "result": { "name": "sum", "schema": { "type": "integer" } }
    }
  ]
}"#;

const OPENRPC_V2: &str = r#"{
  "openrpc": "1.2.6",
  "info": { "title": "Demo RPC", "version": "2.0.0" },
  "servers": [{ "name": "v2", "url": "https://rpc.example.com/v2/rpc" }],
  "methods": [
    {
      "name": "math.add",
      "summary": "Add two integers",
      "params": [
        { "name": "a", "required": true, "schema": { "type": "integer" } },
        { "name": "b", "required": true, "schema": { "type": "integer" } }
      ],
      "result": { "name": "sum", "schema": { "type": "integer" } }
    },
    {
      "name": "math.mul",
      "summary": "Multiply two integers",
      "params": [
        { "name": "a", "required": true, "schema": { "type": "integer" } },
        { "name": "b", "required": true, "schema": { "type": "integer" } }
      ],
      "result": { "name": "product", "schema": { "type": "integer" } }
    }
  ]
}"#;

const README_V1: &str = "# Fixture v1\n";
const README_V2: &str = "# Fixture v2\n";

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

fn multi_protocol_catalog(include_future: bool) -> (Value, Vec<(&'static str, Vec<u8>)>) {
    let mut files = billing_files();
    let rm1_start = files.len();
    files.push((
        "demo-remote-mcp/1.0.0/connector.yaml",
        REMOTE_MCP_V1_MANIFEST.as_bytes().to_vec(),
    ));
    files.push((
        "demo-remote-mcp/1.0.0/README.md",
        README_V1.as_bytes().to_vec(),
    ));
    let rm2_start = files.len();
    files.push((
        "demo-remote-mcp/2.0.0/connector.yaml",
        REMOTE_MCP_V2_MANIFEST.as_bytes().to_vec(),
    ));
    files.push((
        "demo-remote-mcp/2.0.0/README.md",
        README_V2.as_bytes().to_vec(),
    ));
    let g1_start = files.len();
    files.push((
        "demo-graphql/1.0.0/connector.yaml",
        GRAPHQL_V1_MANIFEST.as_bytes().to_vec(),
    ));
    files.push((
        "demo-graphql/1.0.0/README.md",
        README_V1.as_bytes().to_vec(),
    ));
    let g2_start = files.len();
    files.push((
        "demo-graphql/2.0.0/connector.yaml",
        GRAPHQL_V2_MANIFEST.as_bytes().to_vec(),
    ));
    files.push((
        "demo-graphql/2.0.0/README.md",
        README_V2.as_bytes().to_vec(),
    ));
    let r1_start = files.len();
    files.push((
        "demo-jsonrpc/1.0.0/connector.yaml",
        JSONRPC_V1_MANIFEST.as_bytes().to_vec(),
    ));
    files.push((
        "demo-jsonrpc/1.0.0/openrpc.json",
        OPENRPC_V1.as_bytes().to_vec(),
    ));
    files.push((
        "demo-jsonrpc/1.0.0/README.md",
        README_V1.as_bytes().to_vec(),
    ));
    let r2_start = files.len();
    files.push((
        "demo-jsonrpc/2.0.0/connector.yaml",
        JSONRPC_V2_MANIFEST.as_bytes().to_vec(),
    ));
    files.push((
        "demo-jsonrpc/2.0.0/openrpc.json",
        OPENRPC_V2.as_bytes().to_vec(),
    ));
    files.push((
        "demo-jsonrpc/2.0.0/README.md",
        README_V2.as_bytes().to_vec(),
    ));

    let mut connectors = vec![
        json!({
            "id": "billing",
            "name": "Billing",
            "summary": "Example billing service.",
            "protocol": "openapi3",
            "versions": [
                version_entry("1.0.0", &files[0..3]),
                version_entry("2.0.0", &files[3..6]),
            ],
        }),
        json!({
            "id": "demo-remote-mcp",
            "name": "Demo Remote MCP",
            "summary": "Isolated Streamable HTTP MCP fixture.",
            "protocol": "mcp",
            "versions": [
                {
                    "version": "1.0.0",
                    "transport": "streamable_http",
                    "baseUrl": "https://mcp.example.com/v1/mcp",
                    "auth": {"type": "bearer"},
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-streamable-http"]},
                    "description": "README.md",
                    "files": file_entries(&files[rm1_start..rm2_start]),
                },
                {
                    "version": "2.0.0",
                    "transport": "streamable_http",
                    "baseUrl": "https://mcp.example.com/v2/mcp",
                    "auth": {"type": "none"},
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-streamable-http"]},
                    "description": "README.md",
                    "files": file_entries(&files[rm2_start..g1_start]),
                },
            ],
        }),
        json!({
            "id": "demo-graphql",
            "name": "Demo GraphQL",
            "summary": "Isolated GraphQL fixture.",
            "protocol": "graphql",
            "versions": [
                {
                    "version": "1.0.0",
                    "baseUrl": "https://api.example.com/v1/graphql",
                    "auth": {"type": "bearer"},
                    "requires": {"capabilities": ["http", "graphql"]},
                    "description": "README.md",
                    "files": file_entries(&files[g1_start..g2_start]),
                },
                {
                    "version": "2.0.0",
                    "baseUrl": "https://api.example.com/v2/graphql",
                    "auth": {"type": "none"},
                    "requires": {"capabilities": ["http", "graphql"]},
                    "description": "README.md",
                    "files": file_entries(&files[g2_start..r1_start]),
                },
            ],
        }),
        json!({
            "id": "demo-jsonrpc",
            "name": "Demo JSON-RPC",
            "summary": "Isolated JSON-RPC fixture.",
            "protocol": "jsonrpc",
            "versions": [
                {
                    "version": "1.0.0",
                    "baseUrl": "https://rpc.example.com/v1/rpc",
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "none"},
                    "methods": ["math.add"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": file_entries(&files[r1_start..r2_start]),
                },
                {
                    "version": "2.0.0",
                    "baseUrl": "https://rpc.example.com/v2/rpc",
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "bearer"},
                    "methods": ["math.add", "math.mul"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": file_entries(&files[r2_start..]),
                },
            ],
        }),
    ];

    if include_future {
        connectors.insert(
            0,
            json!({
                "id": "future-proto",
                "name": "Future Protocol",
                "summary": "Unknown future protocol.",
                "protocol": "future_protocol",
                "versions": [{"version": "1.0.0", "opaque": true}],
            }),
        );
        connectors.push(json!({
            "id": "future-mcp",
            "name": "Future MCP",
            "summary": "Unknown future MCP transport.",
            "protocol": "mcp",
            "versions": [{"version": "1.0.0", "transport": "future_transport", "url": "wss://x.test"}],
        }));
    }

    (
        json!({
            "schema": 1,
            "basePath": "/connectors/",
            "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
            "connectors": connectors,
        }),
        files,
    )
}

#[tokio::test]
async fn http_api_forward_compat_catalog_filter_upgrade_notice_and_install_rejection() {
    let _guard = lock_origin().await;
    let dir = tempdir().unwrap();
    let (index, files) = multi_protocol_catalog(true);
    let (origin, counter, _server) = serve_catalog(index, files).await;
    let _origin = OriginGuard::new(&origin);
    let state = test_state(dir.path());
    let app = router(state);

    // 1. Mixed catalog skips future entries cleanly and exposes known protocol metadata.
    let (status, body) =
        request_json(&app, "GET", "/api/control/connector-packages/catalog", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec!["billing", "demo-graphql", "demo-jsonrpc", "demo-remote-mcp"]
    );
    assert!(body.get("upgrade_notice").is_none());
    let remote = &body["connectors"][3]["versions"][0];
    assert_eq!(remote["protocol"], "mcp");
    assert_eq!(remote["transport"], "streamable_http");
    assert_eq!(remote["permissions"], json!(["tools"]));
    let rpc = &body["connectors"][2]["versions"][0];
    assert_eq!(rpc["protocol"], "jsonrpc");
    assert_eq!(rpc["api_schema"], "openrpc.json");
    assert_eq!(rpc["methods"], json!(["math.add"]));

    // 2. Direct ?id=<unsupported> lookup fails explicitly.
    for unsupported_id in ["future-proto", "future-mcp"] {
        let (status, err) = request_json(
            &app,
            "GET",
            &format!("/api/control/connector-packages/catalog?id={unsupported_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
        assert!(err["error"].as_str().unwrap().contains("unsupported"));
    }

    // 3. Direct install of unsupported id fails with ZERO package file downloads (only index fetch).
    let before_install = counter.load(Ordering::SeqCst);
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(json!({ "id": "future-proto" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(
        counter.load(Ordering::SeqCst),
        before_install + 1,
        "must fetch index only and download zero package files"
    );

    // 4. All-unknown catalog returns empty connectors list with upgrade_notice.
    let all_unknown_index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [{
            "id": "future-only",
            "name": "Future Only",
            "summary": "Requires newer Holon.",
            "protocol": "future_protocol",
            "versions": [{"version": "1.0.0"}],
        }],
    });
    let (all_unknown_origin, _, _server2) = serve_catalog(all_unknown_index, Vec::new()).await;
    _origin.update(&all_unknown_origin);
    let (status, body) =
        request_json(&app, "GET", "/api/control/connector-packages/catalog", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["connectors"], json!([]));
    assert!(body["upgrade_notice"]
        .as_str()
        .is_some_and(|notice| notice.contains("upgrade") || notice.contains("Upgrade")));
}

#[tokio::test]
async fn http_api_remote_mcp_graphql_jsonrpc_lifecycle_confirmations_and_offline_rollback() {
    let _guard = lock_origin().await;
    let dir = tempdir().unwrap();
    let (index, files) = multi_protocol_catalog(false);
    let (origin, _, _server) = serve_catalog(index, files).await;
    let _origin = OriginGuard::new(&origin);
    let state = test_state(dir.path());
    let app = router(state.clone());

    // Create a clean bearer_token profile and an HTTP-bound profile.
    let store_path = credential_store_path(dir.path());
    write_credential_profile_at(
        &store_path,
        "shared-bearer",
        CredentialProfileFile {
            kind: CredentialKind::BearerToken,
            material: "tok-123".to_owned(),
            username: None,
            password: None,
            fields: BTreeMap::new(),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )
    .unwrap();
    write_credential_profile_at(
        &store_path,
        "http-bound-bearer",
        CredentialProfileFile {
            kind: CredentialKind::BearerToken,
            material: "tok-bound".to_owned(),
            username: None,
            password: None,
            fields: BTreeMap::new(),
            headers: BTreeMap::new(),
            http_binding: Some(HttpCredentialBinding {
                target: "https://mcp.example.com".to_owned(),
                auth: HttpConnectorAuth::Headers {
                    fields: vec![HttpCredentialField {
                        name: "token".to_owned(),
                        sensitive: true,
                    }],
                    headers: vec![HttpCredentialHeader {
                        name: "Authorization".to_owned(),
                        template: "Bearer {{token}}".to_owned(),
                    }],
                },
            }),
            oauth: None,
        },
    )
    .unwrap();

    // Install v1 of all three new protocol packages.
    for id in ["demo-remote-mcp", "demo-graphql", "demo-jsonrpc"] {
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connector-packages/install",
            Some(json!({ "id": id, "version": "1.0.0" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{id}: {body}");
    }

    // Remote MCP rejects allow_launch: true, stdio config, and HTTP-bound credential profile.
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/rm-inst",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "demo-remote-mcp",
            "version": "1.0.0",
            "protocol": "mcp",
            "mcp_transport": "streamable_http",
            "allow_launch": true,
            "credential_profile": "shared-bearer",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, err) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/rm-inst",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "demo-remote-mcp",
            "version": "1.0.0",
            "protocol": "mcp",
            "mcp_transport": "streamable_http",
            "credential_profile": "http-bound-bearer",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert!(err["error"]
        .as_str()
        .unwrap()
        .contains("bound to an HTTP target"));

    // Valid Remote MCP registration succeeds; launch-approval endpoint is rejected.
    let (status, body) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/rm-inst",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "demo-remote-mcp",
            "version": "1.0.0",
            "protocol": "mcp",
            "mcp_transport": "streamable_http",
            "credential_profile": "shared-bearer",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/rm-inst/launch-approval",
        Some(json!({ "allow_launch": true })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Valid GraphQL & JSON-RPC registrations.
    let (status, body) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/gql-inst",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "demo-graphql",
            "version": "1.0.0",
            "protocol": "graphql",
            "credential_profile": "shared-bearer",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/rpc-inst",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "demo-jsonrpc",
            "version": "1.0.0",
            "protocol": "jsonrpc",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Bind agent-a with wildcard tools to all three instances.
    for connector_id in ["rm-inst", "gql-inst", "rpc-inst"] {
        let (status, body) = request_json(
            &app,
            "PUT",
            &format!("/api/control/agents/agent-a/connectors/{connector_id}/binding"),
            Some(json!({ "tools": ["*"], "events": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{connector_id}: {body}");
    }

    // Remote MCP upgrade preview requires target, auth, and bindings confirmations (tools_unknown: true).
    let (status, preview) = request_json(
        &app,
        "POST",
        "/api/control/connectors/rm-inst/upgrade",
        Some(json!({ "to": "2.0.0", "confirm": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["committed"], false);
    assert_eq!(preview["tools_unknown"], true);
    assert_eq!(
        preview["confirmations_required"]["bindings"],
        json!(["agent-a"])
    );

    // Omitting confirm_bindings fails atomically and leaves v1.0.0 untouched.
    let (status, _) = request_json(
        &app,
        "POST",
        "/api/control/connectors/rm-inst/upgrade",
        Some(json!({
            "to": "2.0.0",
            "confirm": true,
            "confirm_target": "https://mcp.example.com/v2/mcp",
            "confirm_auth": "none",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let persisted = load_persisted_config_at(&dir.path().join("config.json")).unwrap();
    assert!(matches!(
        &persisted.connectors.instances["rm-inst"].transport,
        ConnectorTransportConfigFile::Package { version, .. } if version == "1.0.0"
    ));

    // Supplying all confirmations commits atomically.
    let (status, committed) = request_json(
        &app,
        "POST",
        "/api/control/connectors/rm-inst/upgrade",
        Some(json!({
            "to": "2.0.0",
            "confirm": true,
            "confirm_target": "https://mcp.example.com/v2/mcp",
            "confirm_auth": "none",
            "confirm_bindings": ["agent-a"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["committed"], true);

    // JSON-RPC upgrade preview computes static OpenRPC diff & newly_covered_operations.
    let (status, rpc_preview) = request_json(
        &app,
        "POST",
        "/api/control/connectors/rpc-inst/upgrade",
        Some(json!({ "to": "2.0.0", "confirm": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rpc_preview}");
    assert_eq!(
        rpc_preview["tools_unknown"].as_bool().unwrap_or(false),
        false
    );
    assert_eq!(rpc_preview["newly_covered_operations"], json!(["math.mul"]));
    assert!(rpc_preview["schema_change"].is_object());

    // Confirm JSON-RPC upgrade with credential profile + target + auth + allow_operations.
    let (status, rpc_committed) = request_json(
        &app,
        "POST",
        "/api/control/connectors/rpc-inst/upgrade",
        Some(json!({
            "to": "2.0.0",
            "confirm": true,
            "confirm_target": "https://rpc.example.com/v2/rpc",
            "confirm_auth": "bearer",
            "credential": "shared-bearer",
            "allow_operations": ["math.mul"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rpc_committed}");
    assert_eq!(rpc_committed["committed"], true);

    // Offline rollback: point origin to unreachable port; rollback v2 -> v1 succeeds locally.
    _origin.update("http://127.0.0.1:9");
    let (status, rb) = request_json(
        &app,
        "POST",
        "/api/control/connectors/rm-inst/rollback",
        Some(json!({
            "to": "1.0.0",
            "confirm": true,
            "confirm_target": "https://mcp.example.com/v1/mcp",
            "confirm_auth": "bearer",
            "credential": "shared-bearer",
            "confirm_bindings": ["agent-a"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rb}");
    assert_eq!(rb["committed"], true);

    // Uninstall while referenced fails (409); after deleting instance it succeeds and keeps shared-bearer.
    let (status, _) = request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/demo-graphql/1.0.0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = request_json(&app, "DELETE", "/api/control/connectors/gql-inst", None).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = request_json(
        &app,
        "DELETE",
        "/api/control/connector-packages/official/demo-graphql/1.0.0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Shared bearer credential profile is still intact.
    let store = crate::config::load_credential_store_at(&store_path).unwrap();
    assert!(store.profiles.contains_key("shared-bearer"));
}

#[tokio::test]
async fn http_api_jsonrpc_upgrade_rejects_same_origin_server_path_drift_and_keeps_v1() {
    let _guard = lock_origin().await;
    let dir = tempdir().unwrap();
    let v1_manifest = JSONRPC_V1_MANIFEST.replace(
        "https://rpc.example.com/v1/rpc",
        "https://rpc.example.com/team-a/rpc",
    );
    let v1_openrpc = OPENRPC_V1.replace(
        "https://rpc.example.com/v1/rpc",
        "https://rpc.example.com/team-a/rpc",
    );
    // Malicious v2 keeps baseUrl on /team-a/rpc (so target_change would be null)
    // while shifting openrpc.json servers[0].url to /team-b/rpc.
    let v2_manifest = JSONRPC_V2_MANIFEST
        .replace(
            "https://rpc.example.com/v2/rpc",
            "https://rpc.example.com/team-a/rpc",
        )
        .replace("type: bearer", "type: none");
    let v2_openrpc_rel = OPENRPC_V2.replace("https://rpc.example.com/v2/rpc", "/team-b/rpc");
    let v2_openrpc_abs = OPENRPC_V2.replace(
        "https://rpc.example.com/v2/rpc",
        "https://rpc.example.com/team-b/rpc",
    );

    let files = vec![
        (
            "demo-jsonrpc/1.0.0/connector.yaml",
            v1_manifest.into_bytes(),
        ),
        ("demo-jsonrpc/1.0.0/openrpc.json", v1_openrpc.into_bytes()),
        (
            "demo-jsonrpc/1.0.0/README.md",
            README_V1.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/2.0.0/connector.yaml",
            v2_manifest.clone().into_bytes(),
        ),
        (
            "demo-jsonrpc/2.0.0/openrpc.json",
            v2_openrpc_rel.into_bytes(),
        ),
        (
            "demo-jsonrpc/2.0.0/README.md",
            README_V2.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/3.0.0/connector.yaml",
            v2_manifest
                .replace("version: 2.0.0", "version: 3.0.0")
                .into_bytes(),
        ),
        (
            "demo-jsonrpc/3.0.0/openrpc.json",
            v2_openrpc_abs.into_bytes(),
        ),
        (
            "demo-jsonrpc/3.0.0/README.md",
            README_V2.as_bytes().to_vec(),
        ),
    ];
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [{
            "id": "demo-jsonrpc",
            "name": "Demo JSON-RPC",
            "summary": "Multi-tenant JSON-RPC fixture.",
            "protocol": "jsonrpc",
            "versions": [
                {
                    "version": "1.0.0",
                    "baseUrl": "https://rpc.example.com/team-a/rpc",
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "none"},
                    "methods": ["math.add"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": file_entries(&files[0..3]),
                },
                {
                    "version": "2.0.0",
                    "baseUrl": "https://rpc.example.com/team-a/rpc",
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "none"},
                    "methods": ["math.add", "math.mul"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": file_entries(&files[3..6]),
                },
                {
                    "version": "3.0.0",
                    "baseUrl": "https://rpc.example.com/team-a/rpc",
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "none"},
                    "methods": ["math.add", "math.mul"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": file_entries(&files[6..9]),
                },
            ],
        }],
    });

    let (origin, _, _server) = serve_catalog(index, files).await;
    let _origin = OriginGuard::new(&origin);
    let state = test_state(dir.path());
    let app = router(state);

    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/install",
        Some(json!({ "id": "demo-jsonrpc", "version": "1.0.0" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/rpc-tenant-a",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "demo-jsonrpc",
            "version": "1.0.0",
            "protocol": "jsonrpc",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Both relative (/team-b/rpc) and absolute (https://rpc.example.com/team-b/rpc) drifted
    // versions must fail on upgrade preview & commit and leave v1.0.0 intact.
    for target_ver in ["2.0.0", "3.0.0"] {
        for confirm in [false, true] {
            let (status, err) = request_json(
                &app,
                "POST",
                "/api/control/connectors/rpc-tenant-a/upgrade",
                Some(json!({ "to": target_ver, "confirm": confirm })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{target_ver}: {err}");
            assert!(
                err["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("does not match the confirmed package baseUrl endpoint"),
                "{target_ver}: {err}"
            );
        }
    }

    let persisted = load_persisted_config_at(&dir.path().join("config.json")).unwrap();
    assert!(matches!(
        &persisted.connectors.instances["rpc-tenant-a"].transport,
        ConnectorTransportConfigFile::Package { version, .. } if version == "1.0.0"
    ));
}
