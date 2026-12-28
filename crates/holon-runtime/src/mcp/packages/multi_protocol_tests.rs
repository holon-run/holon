//! Issue #5790 multi-protocol catalog & package runtime unit tests:
//! - Five-protocol mixed catalog (OpenAPI 3, MCP stdio, Remote MCP Streamable HTTP,
//!   GraphQL, JSON-RPC with pinned local OpenRPC JSON).
//! - Forward-compatible index consumption (skip unknown protocols & consistent
//!   unknown MCP transports regardless of position; strict failure on structural
//!   errors, duplicate ids, mixed MCP transports, or invalid known branches;
//!   explicit rejection on direct id query/install with zero file downloads).
//! - Strict manifest, lock, OpenRPC, capability, and auth validation.
//! - Switch diff computation for dynamic toolsets (`tools_unknown`) and OpenRPC
//!   static diffs (`schema_change`, operation diffs).

use super::*;
use axum::response::IntoResponse;
use axum::{routing::get, Router};
use holon_config::{
    ConnectorBindingConfigFile, ConnectorPackageSource, CredentialKind, CredentialProfileFile,
    HttpConnectorAuth, HttpCredentialBinding, HttpCredentialField, HttpCredentialHeader,
    OAuthCredentialState,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const BILLING_V1_MANIFEST: &str =
    include_str!("../../../../../connectors/billing/1.0.0/connector.yaml");
const BILLING_V1_SCHEMA: &str =
    include_str!("../../../../../connectors/billing/1.0.0/openapi.yaml");
const BILLING_V1_README: &str = include_str!("../../../../../connectors/billing/1.0.0/README.md");

const STDIO_V1_MANIFEST: &str = r#"formatVersion: 1
id: demo-stdio
version: 1.0.0
name: Demo Stdio MCP
summary: Isolated stdio MCP fixture.
description: README.md
protocol: mcp
transport: stdio
command: npx
args:
  - -y
  - "@holon-run/demo-stdio@1.0.0"
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#;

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
    },
    {
      "name": "math.sub",
      "summary": "Subtract two integers",
      "params": [
        { "name": "a", "required": true, "schema": { "type": "integer" } },
        { "name": "b", "required": true, "schema": { "type": "integer" } }
      ],
      "result": { "name": "diff", "schema": { "type": "integer" } }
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
      "summary": "Add numbers with optional precision",
      "params": [
        { "name": "a", "required": true, "schema": { "type": "number" } },
        { "name": "b", "required": true, "schema": { "type": "number" } }
      ],
      "result": { "name": "sum", "schema": { "type": "number" } }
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

const FIXTURE_README_V1: &str = "# Fixture v1\n\nIsolated multi-protocol fixture.\n";
const FIXTURE_README_V2: &str = "# Fixture v2\n\nUpdated fixture description.\n";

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

fn five_protocol_files() -> Vec<(&'static str, Vec<u8>)> {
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
            "demo-stdio/1.0.0/connector.yaml",
            STDIO_V1_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-stdio/1.0.0/README.md",
            FIXTURE_README_V1.as_bytes().to_vec(),
        ),
        (
            "demo-remote-mcp/1.0.0/connector.yaml",
            REMOTE_MCP_V1_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-remote-mcp/1.0.0/README.md",
            FIXTURE_README_V1.as_bytes().to_vec(),
        ),
        (
            "demo-remote-mcp/2.0.0/connector.yaml",
            REMOTE_MCP_V2_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-remote-mcp/2.0.0/README.md",
            FIXTURE_README_V2.as_bytes().to_vec(),
        ),
        (
            "demo-graphql/1.0.0/connector.yaml",
            GRAPHQL_V1_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-graphql/1.0.0/README.md",
            FIXTURE_README_V1.as_bytes().to_vec(),
        ),
        (
            "demo-graphql/2.0.0/connector.yaml",
            GRAPHQL_V2_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-graphql/2.0.0/README.md",
            FIXTURE_README_V2.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/1.0.0/connector.yaml",
            JSONRPC_V1_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/1.0.0/openrpc.json",
            OPENRPC_V1.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/1.0.0/README.md",
            FIXTURE_README_V1.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/2.0.0/connector.yaml",
            JSONRPC_V2_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/2.0.0/openrpc.json",
            OPENRPC_V2.as_bytes().to_vec(),
        ),
        (
            "demo-jsonrpc/2.0.0/README.md",
            FIXTURE_README_V2.as_bytes().to_vec(),
        ),
    ]
}

fn five_protocol_connector_entries() -> Vec<Value> {
    let files = five_protocol_files();
    vec![
        json!({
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
        }),
        json!({
            "id": "demo-stdio",
            "name": "Demo Stdio MCP",
            "summary": "Isolated stdio MCP fixture.",
            "protocol": "mcp",
            "versions": [{
                "version": "1.0.0",
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "@holon-run/demo-stdio@1.0.0"],
                "permissions": ["tools"],
                "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                "description": "README.md",
                "files": file_records(&files[3..5]),
            }],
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
                    "files": file_records(&files[5..7]),
                },
                {
                    "version": "2.0.0",
                    "transport": "streamable_http",
                    "baseUrl": "https://mcp.example.com/v2/mcp",
                    "auth": {"type": "none"},
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-streamable-http"]},
                    "description": "README.md",
                    "files": file_records(&files[7..9]),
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
                    "files": file_records(&files[9..11]),
                },
                {
                    "version": "2.0.0",
                    "baseUrl": "https://api.example.com/v2/graphql",
                    "auth": {"type": "none"},
                    "requires": {"capabilities": ["http", "graphql"]},
                    "description": "README.md",
                    "files": file_records(&files[11..13]),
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
                    "methods": ["math.add", "math.sub"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": file_records(&files[13..16]),
                },
                {
                    "version": "2.0.0",
                    "baseUrl": "https://rpc.example.com/v2/rpc",
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "bearer"},
                    "methods": ["math.add", "math.mul"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": file_records(&files[16..19]),
                },
            ],
        }),
    ]
}

fn catalog_index_with(connectors: Vec<Value>) -> Value {
    json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": connectors,
    })
}

fn future_protocol_entry() -> Value {
    json!({
        "id": "future-grpc",
        "name": "Future gRPC",
        "summary": "Fictional future protocol entry.",
        "protocol": "future_protocol",
        "versions": [{
            "version": "1.0.0",
            "protoDescriptor": "service.pb",
            "futureOpaqueBlob": {"nested": [1, 2, 3]},
            "requires": {"capabilities": ["future_protocol"]},
            "files": [],
        }],
    })
}

fn future_mcp_transport_entry() -> Value {
    json!({
        "id": "future-mcp-ws",
        "name": "Future MCP WebSocket",
        "summary": "Fictional future MCP transport entry.",
        "protocol": "mcp",
        "versions": [
            {
                "version": "1.0.0",
                "transport": "future_transport",
                "socketEndpoint": "wss://mcp.example.com/ws",
                "futureSettings": {"keepalive": 30},
            },
            {
                "version": "2.0.0",
                "transport": "future_transport",
                "socketEndpoint": "wss://mcp.example.com/v2/ws",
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
async fn five_protocol_mixed_catalog_installs_verifies_and_loads_offline() {
    let home = tempfile::tempdir().unwrap();
    let index_json = catalog_index_with(five_protocol_connector_entries());
    let (origin, counter) = serve_catalog(index_json, five_protocol_files()).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();

    assert_eq!(index.connectors.len(), 5);
    assert!(index.skipped_unsupported.is_empty());

    for id in [
        "billing",
        "demo-stdio",
        "demo-remote-mcp",
        "demo-graphql",
        "demo-jsonrpc",
    ] {
        let (connector, version, _) = index.version(id, Some("1.0.0")).unwrap();
        let (outcome, lock) = install_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            connector,
            version,
        )
        .await
        .unwrap();
        assert_eq!(outcome, InstallOutcome::Installed);
        assert_eq!(lock.id, id);
        assert_eq!(lock.version, "1.0.0");
    }

    let fetches_after_install = counter.load(Ordering::SeqCst);

    // Offline load succeeds with zero additional HTTP requests and preserves full baseUrl paths.
    let remote_pkg = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-remote-mcp",
        "1.0.0",
    )
    .unwrap();
    assert!(remote_pkg.lock.is_remote_mcp());
    assert!(!remote_pkg.lock.is_mcp_stdio());
    assert_eq!(remote_pkg.lock.base_url, "https://mcp.example.com/v1/mcp");
    assert_eq!(remote_pkg.lock.auth_type, "bearer");
    assert!(remote_pkg.lock.mcp.is_none());
    assert_eq!(
        remote_pkg.lock.remote_mcp.as_ref().unwrap().transport,
        "streamable_http"
    );

    let gql_pkg = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-graphql",
        "1.0.0",
    )
    .unwrap();
    assert!(gql_pkg.lock.is_graphql());
    assert_eq!(gql_pkg.lock.base_url, "https://api.example.com/v1/graphql");
    assert!(gql_pkg.lock.api_schema.is_none());

    let rpc_pkg = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-jsonrpc",
        "1.0.0",
    )
    .unwrap();
    assert!(rpc_pkg.lock.is_jsonrpc());
    assert_eq!(rpc_pkg.lock.base_url, "https://rpc.example.com/v1/rpc");
    assert_eq!(rpc_pkg.lock.api_schema.as_deref(), Some("openrpc.json"));
    let doc = load_package_openrpc_document(&rpc_pkg).await.unwrap();
    let ops = openrpc_operation_inventory(&doc);
    assert_eq!(
        ops.keys().cloned().collect::<Vec<_>>(),
        vec!["math.add".to_owned(), "math.sub".to_owned()]
    );
    assert_eq!(counter.load(Ordering::SeqCst), fetches_after_install);

    // Tampering with openrpc.json fails closed locally without contacting the catalog.
    std::fs::write(
        rpc_pkg.local_path("openrpc.json"),
        br#"{"openrpc":"1.2.6"}"#,
    )
    .unwrap();
    let err = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-jsonrpc",
        "1.0.0",
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("digest") || err.to_string().contains("bytes"),
        "expected integrity failure, got: {err}"
    );
    assert_eq!(counter.load(Ordering::SeqCst), fetches_after_install);
}

#[test]
fn forward_compat_skips_unknown_protocol_and_mcp_transport_in_all_positions() {
    let base_entries = five_protocol_connector_entries();
    let baseline = parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(base_entries.clone())).unwrap(),
    )
    .unwrap();
    assert_eq!(baseline.connectors.len(), 5);
    assert!(baseline.skipped_unsupported.is_empty());

    // Insert fictional future_protocol and future_transport before, between, and after valid entries.
    let mut before = vec![future_protocol_entry(), future_mcp_transport_entry()];
    before.extend(base_entries.clone());

    let mut between = vec![base_entries[0].clone(), future_protocol_entry()];
    between.push(base_entries[1].clone());
    between.push(future_mcp_transport_entry());
    between.extend(base_entries[2..].iter().cloned());

    let mut after = base_entries.clone();
    after.push(future_protocol_entry());
    after.push(future_mcp_transport_entry());

    for (label, entries) in [("before", before), ("between", between), ("after", after)] {
        let parsed = parse_catalog_index(
            "https://holon.run",
            &serde_json::to_vec(&catalog_index_with(entries)).unwrap(),
        )
        .unwrap_or_else(|err| panic!("variant '{label}' failed: {err}"));
        assert_eq!(
            format!("{:#?}", parsed.connectors),
            format!("{:#?}", baseline.connectors),
            "known connectors must match baseline identically for '{label}'"
        );
        assert_eq!(parsed.skipped_unsupported.len(), 2);

        let err_proto = parsed.version("future-grpc", None).unwrap_err().to_string();
        assert!(
            err_proto.contains("future_protocol") && err_proto.contains("unsupported"),
            "unexpected future_protocol error: {err_proto}"
        );
        let err_mcp = parsed
            .version("future-mcp-ws", None)
            .unwrap_err()
            .to_string();
        assert!(
            err_mcp.contains("future_transport") && err_mcp.contains("unsupported"),
            "unexpected future_transport error: {err_mcp}"
        );
    }

    // All-unknown catalog succeeds with empty connectors list and 2 unsupported entries.
    let all_unknown = parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![
            future_protocol_entry(),
            future_mcp_transport_entry(),
        ]))
        .unwrap(),
    )
    .unwrap();
    assert!(all_unknown.connectors.is_empty());
    assert_eq!(all_unknown.skipped_unsupported.len(), 2);

    // Strict structural & discriminator errors STILL fail!
    // 1) Duplicate id between unknown and known entry.
    let mut dup_unknown = future_protocol_entry();
    dup_unknown["id"] = json!("billing");
    let mut with_dup = base_entries.clone();
    with_dup.push(dup_unknown);
    let err = parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(with_dup)).unwrap(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("duplicate connector id 'billing'"));

    // 2) Missing protocol discriminator.
    let mut missing_proto = future_protocol_entry();
    missing_proto.as_object_mut().unwrap().remove("protocol");
    assert!(parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![missing_proto])).unwrap()
    )
    .is_err());

    // 3) Mixed MCP transports on the same connector id (stdio + future_transport).
    let mut mixed_mcp = future_mcp_transport_entry();
    mixed_mcp["versions"][0]["transport"] = json!("stdio");
    let err = parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![mixed_mcp])).unwrap(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("switches transport across versions"),
        "unexpected mixed MCP transport error: {err}"
    );

    // 4) MCP entry with missing transport.
    let mut missing_transport = future_mcp_transport_entry();
    missing_transport["versions"][0]
        .as_object_mut()
        .unwrap()
        .remove("transport");
    assert!(parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![missing_transport])).unwrap()
    )
    .is_err());

    // 5) Invalid known branch (GraphQL with apiSchema or unsupported auth).
    let mut bad_gql = base_entries[3].clone();
    bad_gql["versions"][0]["auth"] = json!({"type": "basic"});
    assert!(parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![bad_gql])).unwrap()
    )
    .is_err());
}

#[test]
fn strict_branch_validation_rejects_cross_fields_openrpc_and_auth_violations() {
    // OpenRPC rejections: external $ref, cross-origin server, empty methods, duplicate methods.
    let external_ref = json!({
        "openrpc": "1.2.6",
        "info": { "title": "Bad", "version": "1.0.0" },
        "methods": [{
            "name": "math.add",
            "params": [{ "$ref": "other.json#/components/x" }],
            "result": { "name": "r", "schema": { "type": "integer" } }
        }]
    });
    assert!(parse_openrpc_schema(
        &serde_json::to_vec(&external_ref).unwrap(),
        "openrpc.json",
        "https://rpc.example.com/v1/rpc",
    )
    .unwrap_err()
    .to_string()
    .contains("external"));

    let cross_origin_server = json!({
        "openrpc": "1.2.6",
        "info": { "title": "Bad", "version": "1.0.0" },
        "servers": [{ "url": "https://evil.example.com/rpc" }],
        "methods": [{
            "name": "math.add",
            "params": [],
            "result": { "name": "r", "schema": { "type": "integer" } }
        }]
    });
    assert!(parse_openrpc_schema(
        &serde_json::to_vec(&cross_origin_server).unwrap(),
        "openrpc.json",
        "https://rpc.example.com/v1/rpc",
    )
    .unwrap_err()
    .to_string()
    .contains("does not match the confirmed package baseUrl endpoint"));

    // Relative and absolute same-origin different paths (and query params) must also be rejected.
    for bad_server_url in [
        "/team-b/rpc",
        "../team-b/rpc",
        "https://rpc.example.com/team-b/rpc",
        "/v1/rpc/",
        "/v1/rpc?tenant=b",
    ] {
        let doc = json!({
            "openrpc": "1.2.6",
            "info": { "title": "Bad Path", "version": "1.0.0" },
            "servers": [{ "url": bad_server_url }],
            "methods": [{
                "name": "math.add",
                "params": [],
                "result": { "name": "r", "schema": { "type": "integer" } }
            }]
        });
        assert!(
            parse_openrpc_schema(
                &serde_json::to_vec(&doc).unwrap(),
                "openrpc.json",
                "https://rpc.example.com/v1/rpc",
            )
            .is_err(),
            "expected rejection for server url '{bad_server_url}'"
        );
    }

    // Matching relative and absolute endpoints are accepted.
    for good_server_url in ["/v1/rpc", "rpc", "https://rpc.example.com/v1/rpc"] {
        let doc = json!({
            "openrpc": "1.2.6",
            "info": { "title": "Good Path", "version": "1.0.0" },
            "servers": [{ "url": good_server_url }],
            "methods": [{
                "name": "math.add",
                "params": [],
                "result": { "name": "r", "schema": { "type": "integer" } }
            }]
        });
        parse_openrpc_schema(
            &serde_json::to_vec(&doc).unwrap(),
            "openrpc.json",
            "https://rpc.example.com/v1/rpc",
        )
        .unwrap_or_else(|err| panic!("expected '{good_server_url}' to pass: {err}"));
    }

    let empty_methods = json!({
        "openrpc": "1.2.6",
        "info": { "title": "Bad", "version": "1.0.0" },
        "methods": []
    });
    assert!(parse_openrpc_schema(
        &serde_json::to_vec(&empty_methods).unwrap(),
        "openrpc.json",
        "https://rpc.example.com/v1/rpc",
    )
    .is_err());

    let dup_methods = json!({
        "openrpc": "1.2.6",
        "info": { "title": "Bad", "version": "1.0.0" },
        "methods": [
            { "name": "math.add", "params": [], "result": { "name": "r", "schema": { "type": "integer" } } },
            { "name": "math.add", "params": [], "result": { "name": "r", "schema": { "type": "integer" } } }
        ]
    });
    assert!(parse_openrpc_schema(
        &serde_json::to_vec(&dup_methods).unwrap(),
        "openrpc.json",
        "https://rpc.example.com/v1/rpc",
    )
    .unwrap_err()
    .to_string()
    .contains("duplicate"));

    // Remote MCP cross-field rejection: command on streamable_http entry.
    let mut bad_remote = five_protocol_connector_entries()[2].clone();
    bad_remote["versions"][0]["command"] = json!("npx");
    assert!(parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![bad_remote])).unwrap()
    )
    .is_err());

    // Remote MCP permissions rejection: resources not allowed in v1.
    let mut bad_perms = five_protocol_connector_entries()[2].clone();
    bad_perms["versions"][0]["permissions"] = json!(["tools", "resources"]);
    assert!(parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![bad_perms])).unwrap()
    )
    .is_err());

    // JSON-RPC path traversal in apiSchema rejected.
    let mut bad_rpc_path = five_protocol_connector_entries()[4].clone();
    bad_rpc_path["versions"][0]["apiSchema"] = json!("../openrpc.json");
    assert!(parse_catalog_index(
        "https://holon.run",
        &serde_json::to_vec(&catalog_index_with(vec![bad_rpc_path])).unwrap()
    )
    .is_err());

    // Remote MCP credential boundary: rejects HTTP-bound profiles, accepts plain bearer_token.
    let mut http_bound = CredentialProfileFile {
        kind: CredentialKind::BearerToken,
        material: "tok".to_owned(),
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
    };
    let remote_lock = PackageLock {
        schema: 1,
        source: ConnectorPackageSource::Official,
        origin: "https://holon.run".to_owned(),
        id: "demo-remote-mcp".to_owned(),
        version: "1.0.0".to_owned(),
        name: "Demo Remote MCP".to_owned(),
        summary: "Test".to_owned(),
        description: Some("README.md".to_owned()),
        protocol: "mcp".to_owned(),
        base_url: "https://mcp.example.com/v1/mcp".to_owned(),
        api_schema: None,
        auth_type: "bearer".to_owned(),
        auth: Some(HttpConnectorAuth::Bearer {}),
        capabilities: vec!["mcp".to_owned(), "mcp-streamable-http".to_owned()],
        installed_at: chrono::Utc::now(),
        files: Vec::new(),
        mcp: None,
        remote_mcp: Some(RemoteMcpPackageSpec {
            transport: "streamable_http".to_owned(),
            permissions: vec![McpPermission::Tools],
        }),
    };
    assert!(remote_lock
        .validate_credential(Some(&http_bound))
        .unwrap_err()
        .to_string()
        .contains("bound to an HTTP target"));
    http_bound.http_binding = None;
    remote_lock.validate_credential(Some(&http_bound)).unwrap();
}

#[test]
fn remote_mcp_oauth_package_requires_oauth_profile() {
    let oauth_lock = PackageLock {
        schema: 1,
        source: ConnectorPackageSource::Official,
        origin: "https://holon.run".to_owned(),
        id: "demo-remote-mcp".to_owned(),
        version: "1.0.0".to_owned(),
        name: "Demo Remote MCP".to_owned(),
        summary: "Test".to_owned(),
        description: Some("README.md".to_owned()),
        protocol: "mcp".to_owned(),
        base_url: "https://mcp.example.com/v1/mcp".to_owned(),
        api_schema: None,
        auth_type: "oauth".to_owned(),
        auth: Some(HttpConnectorAuth::OAuth {}),
        capabilities: vec!["mcp".to_owned(), "mcp-streamable-http".to_owned()],
        installed_at: chrono::Utc::now(),
        files: Vec::new(),
        mcp: None,
        remote_mcp: Some(RemoteMcpPackageSpec {
            transport: "streamable_http".to_owned(),
            permissions: vec![McpPermission::Tools],
        }),
    };
    let oauth_profile = CredentialProfileFile {
        kind: CredentialKind::OAuth,
        material: String::new(),
        username: None,
        password: None,
        fields: BTreeMap::new(),
        headers: BTreeMap::new(),
        http_binding: None,
        oauth: Some(OAuthCredentialState {
            token_endpoint: Some("https://todoist.com/oauth/access_token".to_owned()),
            client_id: Some("cid".to_owned()),
            client_secret: None,
            token_endpoint_auth_method: None,
            resource: Some("https://ai.todoist.net/mcp".to_owned()),
            access_token: Some("access".to_owned()),
            refresh_token: Some("refresh".to_owned()),
            token_type: Some("Bearer".to_owned()),
            scopes: vec!["data:read_write".to_owned()],
            expires_at: Some(1_900_000_000),
        }),
    };
    oauth_lock
        .validate_credential(Some(&oauth_profile))
        .unwrap();
    let bearer_profile = CredentialProfileFile::new(CredentialKind::BearerToken, "tok".to_owned());
    assert!(oauth_lock
        .validate_credential(Some(&bearer_profile))
        .unwrap_err()
        .to_string()
        .contains("OAuth credential profile"));
    assert!(oauth_lock.validate_credential(None).is_err());
}

#[test]
fn openapi3_catalog_entry_rejects_oauth_auth() {
    let entry = CatalogVersionEntry {
        version: "1.0.0".to_owned(),
        protocol: "openapi3".to_owned(),
        base_url: "https://api.example.com".to_owned(),
        api_schema: Some("openapi.yaml".to_owned()),
        auth: Some(HttpConnectorAuth::OAuth {}),
        capabilities: vec!["http".to_owned(), "openapi3".to_owned()],
        files: Vec::new(),
        operations: Vec::new(),
        methods: Vec::new(),
        mcp: None,
        remote_mcp: None,
    };
    assert!(entry
        .check_compatibility()
        .unwrap_err()
        .to_string()
        .contains("openapi3 packages do not support oauth auth"));
}

const REMOTE_MCP_OAUTH_MANIFEST: &str = r#"formatVersion: 1
id: demo-remote-mcp-oauth
version: 1.0.0
name: Demo Remote MCP OAuth
summary: Isolated Streamable HTTP MCP OAuth fixture.
description: README.md
protocol: mcp
transport: streamable_http
baseUrl: https://ai.todoist.net/mcp
auth:
  type: oauth
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-streamable-http
"#;

#[tokio::test]
async fn remote_mcp_oauth_catalog_package_installs_and_locks_oauth_auth() {
    let home = tempfile::tempdir().unwrap();
    let files: Vec<(&'static str, Vec<u8>)> = vec![
        (
            "demo-remote-mcp-oauth/1.0.0/connector.yaml",
            REMOTE_MCP_OAUTH_MANIFEST.as_bytes().to_vec(),
        ),
        (
            "demo-remote-mcp-oauth/1.0.0/README.md",
            FIXTURE_README_V1.as_bytes().to_vec(),
        ),
    ];
    let entries = vec![json!({
        "id": "demo-remote-mcp-oauth",
        "name": "Demo Remote MCP OAuth",
        "summary": "Isolated Streamable HTTP MCP OAuth fixture.",
        "protocol": "mcp",
        "versions": [
            {
                "version": "1.0.0",
                "transport": "streamable_http",
                "baseUrl": "https://ai.todoist.net/mcp",
                "auth": {"type": "oauth"},
                "permissions": ["tools"],
                "requires": {"capabilities": ["mcp", "mcp-streamable-http"]},
                "description": "README.md",
                "files": file_records(&files),
            }
        ],
    })];
    let index_json = catalog_index_with(entries);
    let (origin, _) = serve_catalog(index_json, files).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (connector, version, _) = index
        .version("demo-remote-mcp-oauth", Some("1.0.0"))
        .unwrap();
    let (outcome, lock) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        connector,
        version,
    )
    .await
    .unwrap();
    assert_eq!(outcome, InstallOutcome::Installed);
    assert_eq!(lock.auth_type, "oauth");
    assert!(matches!(lock.auth, Some(HttpConnectorAuth::OAuth {})));
    let loaded = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-remote-mcp-oauth",
        "1.0.0",
    )
    .unwrap();
    assert_eq!(loaded.lock.auth_type, "oauth");
}

#[tokio::test]
async fn switch_diff_covers_dynamic_tools_unknown_and_jsonrpc_openrpc_diffs() {
    let home = tempfile::tempdir().unwrap();
    let index_json = catalog_index_with(five_protocol_connector_entries());
    let (origin, _) = serve_catalog(index_json, five_protocol_files()).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();

    for (id, ver) in [
        ("demo-remote-mcp", "1.0.0"),
        ("demo-remote-mcp", "2.0.0"),
        ("demo-graphql", "1.0.0"),
        ("demo-graphql", "2.0.0"),
        ("demo-jsonrpc", "1.0.0"),
        ("demo-jsonrpc", "2.0.0"),
    ] {
        let (c, v, _) = index.version(id, Some(ver)).unwrap();
        install_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            c,
            v,
        )
        .await
        .unwrap();
    }

    // Remote MCP v1 -> v2: tools_unknown = true, target/auth/schema changes populated.
    let (rm1, _, rm1_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-remote-mcp",
        "1.0.0",
    )
    .await
    .unwrap();
    let (rm2, _, rm2_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-remote-mcp",
        "2.0.0",
    )
    .await
    .unwrap();
    let rm_diff = compute_switch_diff(
        "rm-inst",
        &rm1.lock,
        &rm1_ops,
        &rm2.lock,
        &rm2_ops,
        &[ConnectorBindingConfigFile {
            agent_id: "agent-a".to_owned(),
            connector_id: "rm-inst".to_owned(),
            tools: vec!["*".to_owned()],
            events: Vec::new(),
        }],
    );
    assert!(rm_diff.tools_unknown);
    assert_eq!(
        rm_diff.target_change.as_ref().unwrap().to,
        "https://mcp.example.com/v2/mcp"
    );
    assert_eq!(rm_diff.auth_change.as_ref().unwrap().to, "none");
    assert!(rm_diff.schema_change.is_some());
    assert_eq!(rm_diff.bindings.len(), 1);

    // GraphQL v1 -> v2: tools_unknown = true.
    let (g1, _, g1_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-graphql",
        "1.0.0",
    )
    .await
    .unwrap();
    let (g2, _, g2_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-graphql",
        "2.0.0",
    )
    .await
    .unwrap();
    let g_diff = compute_switch_diff("gql-inst", &g1.lock, &g1_ops, &g2.lock, &g2_ops, &[]);
    assert!(g_diff.tools_unknown);
    assert!(g_diff.target_change.is_some());
    assert!(g_diff.auth_change.is_some());

    // JSON-RPC v1 -> v2: static OpenRPC diff computes added/removed/changed methods & grants.
    let (r1, _, r1_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-jsonrpc",
        "1.0.0",
    )
    .await
    .unwrap();
    let (r2, _, r2_ops) = inspect_installed(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-jsonrpc",
        "2.0.0",
    )
    .await
    .unwrap();
    let r_diff = compute_switch_diff(
        "rpc-inst",
        &r1.lock,
        &r1_ops,
        &r2.lock,
        &r2_ops,
        &[
            ConnectorBindingConfigFile {
                agent_id: "agent-wild".to_owned(),
                connector_id: "rpc-inst".to_owned(),
                tools: vec!["*".to_owned()],
                events: Vec::new(),
            },
            ConnectorBindingConfigFile {
                agent_id: "agent-sub".to_owned(),
                connector_id: "rpc-inst".to_owned(),
                tools: vec!["math.sub".to_owned()],
                events: Vec::new(),
            },
        ],
    );
    assert!(!r_diff.tools_unknown);
    assert!(r_diff.schema_change.is_some());
    assert_eq!(r_diff.operations_added.len(), 1);
    assert_eq!(r_diff.operations_added[0].path, "math.mul");
    assert_eq!(r_diff.operations_removed.len(), 1);
    assert_eq!(r_diff.operations_removed[0].path, "math.sub");
    assert_eq!(r_diff.operations_changed.len(), 1);
    assert_eq!(r_diff.operations_changed[0].operation_id, "math.add");
    assert_eq!(r_diff.newly_covered_operations, vec!["math.mul".to_owned()]);
    assert_eq!(r_diff.grants_becoming_inert, vec!["math.sub".to_owned()]);
}

#[tokio::test]
async fn jsonrpc_install_and_reload_reject_same_origin_different_path_servers() {
    for (case_name, bad_server) in [
        ("relative-different-path", "/team-b/rpc"),
        (
            "absolute-different-path",
            "https://rpc.example.com/team-b/rpc",
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let bad_openrpc = json!({
            "openrpc": "1.2.6",
            "info": { "title": "Drifted RPC", "version": "1.0.0" },
            "servers": [{ "url": bad_server }],
            "methods": [{
                "name": "math.add",
                "params": [],
                "result": { "name": "sum", "schema": { "type": "integer" } }
            }]
        })
        .to_string();
        let files = vec![
            (
                "demo-jsonrpc/1.0.0/connector.yaml",
                JSONRPC_V1_MANIFEST.as_bytes().to_vec(),
            ),
            (
                "demo-jsonrpc/1.0.0/openrpc.json",
                bad_openrpc.as_bytes().to_vec(),
            ),
            (
                "demo-jsonrpc/1.0.0/README.md",
                FIXTURE_README_V1.as_bytes().to_vec(),
            ),
        ];
        let index = catalog_index_with(vec![json!({
            "id": "demo-jsonrpc",
            "name": "Demo JSON-RPC",
            "summary": "Isolated JSON-RPC fixture.",
            "protocol": "jsonrpc",
            "versions": [{
                "version": "1.0.0",
                "baseUrl": "https://rpc.example.com/v1/rpc",
                "apiSchema": "openrpc.json",
                "auth": {"type": "none"},
                "methods": ["math.add"],
                "requires": {"capabilities": ["http", "jsonrpc"]},
                "description": "README.md",
                "files": file_records(&files),
            }],
        })]);
        let (origin, _) = serve_catalog(index, files).await;
        let http = catalog_http_client().unwrap();
        let parsed = fetch_catalog_index(&http, &origin).await.unwrap();
        let (connector, version, _) = parsed.version("demo-jsonrpc", Some("1.0.0")).unwrap();

        // 1. Install must reject mismatched OpenRPC server before committing to store.
        let err = install_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            connector,
            version,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("does not match the confirmed package baseUrl endpoint"),
            "{case_name}: unexpected install error: {err}"
        );
        assert!(
            !package_dir(
                home.path(),
                ConnectorPackageSource::Official,
                "demo-jsonrpc",
                "1.0.0"
            )
            .exists(),
            "{case_name}: rejected package must not be committed to store"
        );
    }

    // 2. Reload/load_package must also reject an already-locked on-disk JSON-RPC package
    //    whose openrpc.json declares a mismatched same-origin path (even with valid lock digests).
    let home = tempfile::tempdir().unwrap();
    let index_json = catalog_index_with(five_protocol_connector_entries());
    let (origin, _) = serve_catalog(index_json, five_protocol_files()).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let (c, v, _) = index.version("demo-jsonrpc", Some("1.0.0")).unwrap();
    install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        c,
        v,
    )
    .await
    .unwrap();

    let pkg_dir = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-jsonrpc",
        "1.0.0",
    );
    let drifted_openrpc = OPENRPC_V1.replace("https://rpc.example.com/v1/rpc", "/team-b/rpc");
    std::fs::write(pkg_dir.join("openrpc.json"), drifted_openrpc.as_bytes()).unwrap();
    let mut lock: PackageLock =
        serde_json::from_slice(&std::fs::read(pkg_dir.join(PACKAGE_LOCK_FILE)).unwrap()).unwrap();
    for entry in &mut lock.files {
        if entry.path.ends_with("/openrpc.json") {
            entry.bytes = drifted_openrpc.len() as u64;
            entry.sha256 = sha256_hex(drifted_openrpc.as_bytes());
        }
    }
    std::fs::write(
        pkg_dir.join(PACKAGE_LOCK_FILE),
        serde_json::to_vec_pretty(&lock).unwrap(),
    )
    .unwrap();

    let reload_err = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "demo-jsonrpc",
        "1.0.0",
    )
    .unwrap_err();
    assert!(
        reload_err
            .to_string()
            .contains("does not match the confirmed package baseUrl endpoint"),
        "expected load_package to reject mismatched OpenRPC server, got: {reload_err}"
    );
}
