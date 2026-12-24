//! Issue #5806 connector catalog business categories unit tests:
//! - Official-origin default fallback vs explicit precedence vs third-party
//!   non-backfill (colliding official id on non-official origin stays uncategorized).
//! - Open valid slug acceptance (unknown future slugs accepted by consumers)
//!   and strict rejection of null, empty, >3, duplicate, non-string, invalid
//!   slugs, and categories repeated inside `versions[]`.
//! - All five protocol branches (OpenAPI 3, MCP stdio, Remote MCP, GraphQL,
//!   JSON-RPC) with explicit categories, version category changes, pinned older
//!   version installs whose manifest categories differ from the latest listing,
//!   lock exclusion (categories never written to `package-lock.json`), and
//!   preserved raw-byte manifest digest verification & forbidden-key rejection.

use super::*;
use axum::response::IntoResponse;
use axum::{routing::get, Router};
use holon_config::ConnectorPackageSource;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::tempdir;

const OPENAPI_SCHEMA: &str = r#"openapi: 3.0.3
info:
  title: Sample API
  version: 1.0.0
paths:
  /ping:
    get:
      operationId: ping
      responses:
        '200':
          description: OK
"#;

const OPENRPC_SCHEMA: &str = r#"{
  "openrpc": "1.2.6",
  "info": { "title": "Sample RPC", "version": "1.0.0" },
  "servers": [{ "url": "/v1/rpc" }],
  "methods": [{ "name": "ping", "params": [] }]
}
"#;

const SAMPLE_README: &str = "# Sample\n\nIsolated test fixture.\n";

fn file_entry(id: &str, version: &str, name: &str, content: &[u8]) -> Value {
    json!({
        "path": format!("{id}/{version}/{name}"),
        "bytes": content.len(),
        "sha256": sha256_hex(content),
    })
}

fn minimal_openapi_version(id: &str, version: &str) -> Value {
    json!({
        "version": version,
        "baseUrl": "https://api.example.com",
        "auth": { "type": "none" },
        "requires": { "capabilities": ["http", "openapi3"] },
        "description": "README.md",
        "files": [
            file_entry(id, version, "connector.yaml", b"stub"),
            file_entry(id, version, "README.md", SAMPLE_README.as_bytes()),
            file_entry(id, version, "openapi.yaml", OPENAPI_SCHEMA.as_bytes()),
        ],
        "operations": [{ "method": "GET", "path": "/ping", "operationId": "ping" }],
        "sourcePath": format!("connectors/{id}/{version}"),
    })
}

fn minimal_index(connectors: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {
            "repo": "holon-run/holon",
            "ref": "0123456789abcdef0123456789abcdef01234567",
            "sha": "0123456789abcdef0123456789abcdef01234567"
        },
        "connectors": connectors,
    }))
    .unwrap()
}

async fn serve_files(files: HashMap<String, Vec<u8>>) -> (String, tokio::task::JoinHandle<()>) {
    let files = Arc::new(files);
    let app = Router::new().route(
        "/connectors/{*path}",
        get(
            move |axum::extract::Path(path): axum::extract::Path<String>| {
                let files = Arc::clone(&files);
                async move {
                    match files.get(&path) {
                        Some(bytes) => (axum::http::StatusCode::OK, bytes.clone()).into_response(),
                        None => (axum::http::StatusCode::NOT_FOUND, "not found").into_response(),
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn official_origin_backfills_defaults_explicit_wins_and_third_party_never_backfills() {
    let index_bytes = minimal_index(json!([
        {
            "id": "coingecko",
            "name": "CoinGecko",
            "summary": "Market prices",
            "protocol": "openapi3",
            "versions": [minimal_openapi_version("coingecko", "1.0.0")]
        },
        {
            "id": "defillama",
            "name": "DefiLlama",
            "summary": "DeFi TVL",
            "protocol": "openapi3",
            "versions": [minimal_openapi_version("defillama", "1.0.0")]
        },
        {
            "id": "billing",
            "name": "Billing Override",
            "summary": "Explicit category overrides default",
            "protocol": "openapi3",
            "categories": ["finance", "future-billing-v2"],
            "versions": [minimal_openapi_version("billing", "1.0.0")]
        },
        {
            "id": "unknown-new-id",
            "name": "Unmapped Official",
            "summary": "No default mapping",
            "protocol": "openapi3",
            "versions": [minimal_openapi_version("unknown-new-id", "1.0.0")]
        }
    ]));

    // Official origin: backfills defaults where omitted, explicit wins over default,
    // unknown valid slug preserved, unmatched id stays empty.
    let official = parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &index_bytes).unwrap();
    assert_eq!(
        official.connector("coingecko").unwrap().categories,
        vec!["finance"]
    );
    assert_eq!(
        official.connector("defillama").unwrap().categories,
        vec!["finance", "blockchain"]
    );
    assert_eq!(
        official.connector("billing").unwrap().categories,
        vec!["finance", "future-billing-v2"]
    );
    assert!(official
        .connector("unknown-new-id")
        .unwrap()
        .categories
        .is_empty());

    // Third-party origin with colliding official ids: NEVER backfills defaults;
    // explicit categories still pass through.
    let third_party = parse_catalog_index("https://third-party.example", &index_bytes).unwrap();
    assert!(third_party
        .connector("coingecko")
        .unwrap()
        .categories
        .is_empty());
    assert!(third_party
        .connector("defillama")
        .unwrap()
        .categories
        .is_empty());
    assert_eq!(
        third_party.connector("billing").unwrap().categories,
        vec!["finance", "future-billing-v2"]
    );

    // Loopback test origin is also non-official -> no backfill for colliding id.
    let loopback = parse_catalog_index("http://127.0.0.1:9999", &index_bytes).unwrap();
    assert!(loopback
        .connector("coingecko")
        .unwrap()
        .categories
        .is_empty());
}

#[test]
fn rejects_invalid_categories_in_index_and_version_rows() {
    let invalid_values: Vec<Value> = vec![
        json!(null),
        json!([]),
        json!("finance"),
        json!([123]),
        json!([true]),
        json!([null]),
        json!(["finance", "finance"]),
        json!(["finance", "blockchain", "business", "productivity"]),
        json!(["Finance"]),
        json!(["dev_tools"]),
        json!(["1finance"]),
        json!(["a--b"]),
        json!(["-finance"]),
        json!(["finance-"]),
        json!(["a".repeat(33)]),
        json!(["金融"]),
    ];

    for bad in invalid_values {
        let bytes = minimal_index(json!([{
            "id": "billing",
            "name": "Billing",
            "summary": "Example",
            "protocol": "openapi3",
            "categories": bad,
            "versions": [minimal_openapi_version("billing", "1.0.0")]
        }]));
        assert!(
            parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &bytes).is_err(),
            "expected invalid categories {bad} to be rejected"
        );
    }

    // Categories must never appear inside versions[] entries.
    let mut ver = minimal_openapi_version("billing", "1.0.0");
    ver.as_object_mut()
        .unwrap()
        .insert("categories".into(), json!(["finance"]));
    let bytes = minimal_index(json!([{
        "id": "billing",
        "name": "Billing",
        "summary": "Example",
        "protocol": "openapi3",
        "versions": [ver]
    }]));
    let err = parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &bytes).unwrap_err();
    assert!(err.to_string().contains("categories"), "{err}");

    // Unknown and forbidden fields remain rejected alongside valid categories.
    let bytes = minimal_index(json!([{
        "id": "billing",
        "name": "Billing",
        "summary": "Example",
        "protocol": "openapi3",
        "categories": ["finance"],
        "script": "evil.sh",
        "versions": [minimal_openapi_version("billing", "1.0.0")]
    }]));
    assert!(parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &bytes).is_err());
}

#[tokio::test]
async fn installs_all_five_protocols_with_categories_and_pinned_older_version_mismatch() {
    let openapi_v1 = r#"formatVersion: 1
id: cat-openapi
version: 1.0.0
name: Cat OpenAPI
summary: OpenAPI v1 with finance category.
categories:
  - finance
description: README.md
protocol: openapi3
baseUrl: https://api.example.com
apiSchema: openapi.yaml
auth:
  type: none
requires:
  capabilities:
    - http
    - openapi3
"#;
    let openapi_v2 = r#"formatVersion: 1
id: cat-openapi
version: 2.0.0
name: Cat OpenAPI
summary: OpenAPI v2 with new unknown future slug.
categories:
  - future-ai-v2
  - blockchain
description: README.md
protocol: openapi3
baseUrl: https://api.example.com
apiSchema: openapi.yaml
auth:
  type: none
requires:
  capabilities:
    - http
    - openapi3
"#;
    let mcp_stdio_v1 = r#"formatVersion: 1
id: cat-mcp-stdio
version: 1.0.0
name: Cat MCP Stdio
summary: MCP stdio fixture with categories.
categories:
  - developer-tools
  - custom-future-slug
description: README.md
protocol: mcp
transport: stdio
command: npx
args:
  - -y
  - "@holon-run/cat-mcp@1.0.0"
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#;
    let remote_mcp_v1 = r#"formatVersion: 1
id: cat-remote-mcp
version: 1.0.0
name: Cat Remote MCP
summary: Remote MCP fixture with categories.
categories:
  - communication
description: README.md
protocol: mcp
transport: streamable_http
baseUrl: https://mcp.example.com/v1/mcp
auth:
  type: none
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-streamable-http
"#;
    let graphql_v1 = r#"formatVersion: 1
id: cat-graphql
version: 1.0.0
name: Cat GraphQL
summary: GraphQL fixture with categories.
categories:
  - blockchain
description: README.md
protocol: graphql
baseUrl: https://api.example.com/graphql
auth:
  type: none
requires:
  capabilities:
    - http
    - graphql
"#;
    let jsonrpc_v1 = r#"formatVersion: 1
id: cat-jsonrpc
version: 1.0.0
name: Cat JSON-RPC
summary: JSON-RPC fixture with categories.
categories:
  - finance
  - blockchain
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

    let mut files = HashMap::new();
    files.insert(
        "cat-openapi/1.0.0/connector.yaml".into(),
        openapi_v1.as_bytes().to_vec(),
    );
    files.insert(
        "cat-openapi/1.0.0/README.md".into(),
        SAMPLE_README.as_bytes().to_vec(),
    );
    files.insert(
        "cat-openapi/1.0.0/openapi.yaml".into(),
        OPENAPI_SCHEMA.as_bytes().to_vec(),
    );
    files.insert(
        "cat-openapi/2.0.0/connector.yaml".into(),
        openapi_v2.as_bytes().to_vec(),
    );
    files.insert(
        "cat-openapi/2.0.0/README.md".into(),
        SAMPLE_README.as_bytes().to_vec(),
    );
    files.insert(
        "cat-openapi/2.0.0/openapi.yaml".into(),
        OPENAPI_SCHEMA.as_bytes().to_vec(),
    );
    files.insert(
        "cat-mcp-stdio/1.0.0/connector.yaml".into(),
        mcp_stdio_v1.as_bytes().to_vec(),
    );
    files.insert(
        "cat-mcp-stdio/1.0.0/README.md".into(),
        SAMPLE_README.as_bytes().to_vec(),
    );
    files.insert(
        "cat-remote-mcp/1.0.0/connector.yaml".into(),
        remote_mcp_v1.as_bytes().to_vec(),
    );
    files.insert(
        "cat-remote-mcp/1.0.0/README.md".into(),
        SAMPLE_README.as_bytes().to_vec(),
    );
    files.insert(
        "cat-graphql/1.0.0/connector.yaml".into(),
        graphql_v1.as_bytes().to_vec(),
    );
    files.insert(
        "cat-graphql/1.0.0/README.md".into(),
        SAMPLE_README.as_bytes().to_vec(),
    );
    files.insert(
        "cat-jsonrpc/1.0.0/connector.yaml".into(),
        jsonrpc_v1.as_bytes().to_vec(),
    );
    files.insert(
        "cat-jsonrpc/1.0.0/README.md".into(),
        SAMPLE_README.as_bytes().to_vec(),
    );
    files.insert(
        "cat-jsonrpc/1.0.0/openrpc.json".into(),
        OPENRPC_SCHEMA.as_bytes().to_vec(),
    );

    let index_json = minimal_index(json!([
        {
            "id": "cat-openapi",
            "name": "Cat OpenAPI",
            "summary": "OpenAPI v2 with new unknown future slug.",
            "protocol": "openapi3",
            "categories": ["future-ai-v2", "blockchain"],
            "versions": [
                {
                    "version": "1.0.0",
                    "baseUrl": "https://api.example.com",
                    "auth": { "type": "none" },
                    "requires": { "capabilities": ["http", "openapi3"] },
                    "description": "README.md",
                    "files": [
                        file_entry("cat-openapi", "1.0.0", "connector.yaml", openapi_v1.as_bytes()),
                        file_entry("cat-openapi", "1.0.0", "README.md", SAMPLE_README.as_bytes()),
                        file_entry("cat-openapi", "1.0.0", "openapi.yaml", OPENAPI_SCHEMA.as_bytes()),
                    ],
                    "operations": [{ "method": "GET", "path": "/ping", "operationId": "ping" }],
                    "sourcePath": "connectors/cat-openapi/1.0.0"
                },
                {
                    "version": "2.0.0",
                    "baseUrl": "https://api.example.com",
                    "auth": { "type": "none" },
                    "requires": { "capabilities": ["http", "openapi3"] },
                    "description": "README.md",
                    "files": [
                        file_entry("cat-openapi", "2.0.0", "connector.yaml", openapi_v2.as_bytes()),
                        file_entry("cat-openapi", "2.0.0", "README.md", SAMPLE_README.as_bytes()),
                        file_entry("cat-openapi", "2.0.0", "openapi.yaml", OPENAPI_SCHEMA.as_bytes()),
                    ],
                    "operations": [{ "method": "GET", "path": "/ping", "operationId": "ping" }],
                    "sourcePath": "connectors/cat-openapi/2.0.0"
                }
            ]
        },
        {
            "id": "cat-mcp-stdio",
            "name": "Cat MCP Stdio",
            "summary": "MCP stdio fixture with categories.",
            "protocol": "mcp",
            "categories": ["developer-tools", "custom-future-slug"],
            "versions": [{
                "version": "1.0.0",
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "@holon-run/cat-mcp@1.0.0"],
                "permissions": ["tools"],
                "requires": { "capabilities": ["mcp", "mcp-stdio"] },
                "description": "README.md",
                "files": [
                    file_entry("cat-mcp-stdio", "1.0.0", "connector.yaml", mcp_stdio_v1.as_bytes()),
                    file_entry("cat-mcp-stdio", "1.0.0", "README.md", SAMPLE_README.as_bytes()),
                ],
                "sourcePath": "connectors/cat-mcp-stdio/1.0.0"
            }]
        },
        {
            "id": "cat-remote-mcp",
            "name": "Cat Remote MCP",
            "summary": "Remote MCP fixture with categories.",
            "protocol": "mcp",
            "categories": ["communication"],
            "versions": [{
                "version": "1.0.0",
                "transport": "streamable_http",
                "baseUrl": "https://mcp.example.com/v1/mcp",
                "auth": { "type": "none" },
                "permissions": ["tools"],
                "requires": { "capabilities": ["mcp", "mcp-streamable-http"] },
                "description": "README.md",
                "files": [
                    file_entry("cat-remote-mcp", "1.0.0", "connector.yaml", remote_mcp_v1.as_bytes()),
                    file_entry("cat-remote-mcp", "1.0.0", "README.md", SAMPLE_README.as_bytes()),
                ],
                "sourcePath": "connectors/cat-remote-mcp/1.0.0"
            }]
        },
        {
            "id": "cat-graphql",
            "name": "Cat GraphQL",
            "summary": "GraphQL fixture with categories.",
            "protocol": "graphql",
            "categories": ["blockchain"],
            "versions": [{
                "version": "1.0.0",
                "baseUrl": "https://api.example.com/graphql",
                "auth": { "type": "none" },
                "requires": { "capabilities": ["http", "graphql"] },
                "description": "README.md",
                "files": [
                    file_entry("cat-graphql", "1.0.0", "connector.yaml", graphql_v1.as_bytes()),
                    file_entry("cat-graphql", "1.0.0", "README.md", SAMPLE_README.as_bytes()),
                ],
                "sourcePath": "connectors/cat-graphql/1.0.0"
            }]
        },
        {
            "id": "cat-jsonrpc",
            "name": "Cat JSON-RPC",
            "summary": "JSON-RPC fixture with categories.",
            "protocol": "jsonrpc",
            "categories": ["finance", "blockchain"],
            "versions": [{
                "version": "1.0.0",
                "baseUrl": "https://rpc.example.com/v1/rpc",
                "apiSchema": "openrpc.json",
                "auth": { "type": "none" },
                "requires": { "capabilities": ["http", "jsonrpc"] },
                "description": "README.md",
                "files": [
                    file_entry("cat-jsonrpc", "1.0.0", "connector.yaml", jsonrpc_v1.as_bytes()),
                    file_entry("cat-jsonrpc", "1.0.0", "README.md", SAMPLE_README.as_bytes()),
                    file_entry("cat-jsonrpc", "1.0.0", "openrpc.json", OPENRPC_SCHEMA.as_bytes()),
                ],
                "methods": ["ping"],
                "sourcePath": "connectors/cat-jsonrpc/1.0.0"
            }]
        }
    ]));
    files.insert("index.json".into(), index_json);

    let (origin, server) = serve_files(files).await;
    let http = catalog_http_client().unwrap();
    let index = fetch_catalog_index(&http, &origin).await.unwrap();
    let home = tempdir().unwrap();

    // Install pinned older version cat-openapi@1.0.0 whose manifest categories
    // (`[finance]`) differ from the latest catalog entry (`[future-ai-v2, blockchain]`).
    let (conn, ver_old, _) = index.version("cat-openapi", Some("1.0.0")).unwrap();
    let (outcome, lock_old) = install_version(
        &http,
        home.path(),
        &origin,
        ConnectorPackageSource::Official,
        conn,
        ver_old,
    )
    .await
    .unwrap();
    assert_eq!(outcome, InstallOutcome::Installed);
    let raw_lock = std::fs::read_to_string(
        package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "cat-openapi",
            "1.0.0",
        )
        .join(PACKAGE_LOCK_FILE),
    )
    .unwrap();
    assert!(
        !raw_lock.contains("categories"),
        "categories must never be written to package-lock.json: {raw_lock}"
    );
    // Offline reload verifies raw manifest digest without consulting catalog categories.
    let loaded = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "cat-openapi",
        "1.0.0",
    )
    .unwrap();
    assert_eq!(loaded.lock, lock_old);

    // Install all five protocol branches including unknown valid future slugs.
    for (id, ver) in [
        ("cat-openapi", "2.0.0"),
        ("cat-mcp-stdio", "1.0.0"),
        ("cat-remote-mcp", "1.0.0"),
        ("cat-graphql", "1.0.0"),
        ("cat-jsonrpc", "1.0.0"),
    ] {
        let (c, v, _) = index.version(id, Some(ver)).unwrap();
        let (res, _) = install_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            c,
            v,
        )
        .await
        .unwrap();
        assert_eq!(res, InstallOutcome::Installed, "{id}@{ver}");
        load_package(home.path(), ConnectorPackageSource::Official, id, ver).unwrap();
    }

    // Tampering with manifest categories bytes after install must fail digest verification.
    let manifest_path = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "cat-openapi",
        "1.0.0",
    )
    .join("connector.yaml");
    std::fs::write(&manifest_path, openapi_v1.replace("finance", "business")).unwrap();
    let err = load_package(
        home.path(),
        ConnectorPackageSource::Official,
        "cat-openapi",
        "1.0.0",
    )
    .unwrap_err();
    assert!(err.to_string().contains("corrupted"), "{err}");

    server.abort();
}

#[tokio::test]
async fn rejects_invalid_categories_inside_manifest_yaml() {
    let invalid_blocks = [
        "categories: null\n",
        "categories: []\n",
        "categories: finance\n",
        "categories:\n  - 123\n",
        "categories:\n  - true\n",
        "categories:\n  - null\n",
        "categories:\n  - finance\n  - finance\n",
        "categories:\n  - finance\n  - blockchain\n  - business\n  - productivity\n",
        "categories:\n  - UpperCase\n",
    ];
    for block in invalid_blocks {
        let bad_manifest = format!(
            "formatVersion: 1\nid: bad-cat\nversion: 1.0.0\nname: Bad\nsummary: Bad\n{block}description: README.md\nprotocol: openapi3\nbaseUrl: https://api.example.com\napiSchema: openapi.yaml\nauth:\n  type: none\nrequires:\n  capabilities:\n    - http\n    - openapi3\n"
        );
        let mut files = HashMap::new();
        files.insert(
            "bad-cat/1.0.0/connector.yaml".into(),
            bad_manifest.as_bytes().to_vec(),
        );
        files.insert(
            "bad-cat/1.0.0/README.md".into(),
            SAMPLE_README.as_bytes().to_vec(),
        );
        files.insert(
            "bad-cat/1.0.0/openapi.yaml".into(),
            OPENAPI_SCHEMA.as_bytes().to_vec(),
        );
        let index_json = minimal_index(json!([{
            "id": "bad-cat",
            "name": "Bad",
            "summary": "Bad",
            "protocol": "openapi3",
            "versions": [{
                "version": "1.0.0",
                "baseUrl": "https://api.example.com",
                "auth": { "type": "none" },
                "requires": { "capabilities": ["http", "openapi3"] },
                "description": "README.md",
                "files": [
                    file_entry("bad-cat", "1.0.0", "connector.yaml", bad_manifest.as_bytes()),
                    file_entry("bad-cat", "1.0.0", "README.md", SAMPLE_README.as_bytes()),
                    file_entry("bad-cat", "1.0.0", "openapi.yaml", OPENAPI_SCHEMA.as_bytes()),
                ],
                "operations": [{ "method": "GET", "path": "/ping", "operationId": "ping" }],
                "sourcePath": "connectors/bad-cat/1.0.0"
            }]
        }]));
        files.insert("index.json".into(), index_json);
        let (origin, server) = serve_files(files).await;
        let http = catalog_http_client().unwrap();
        let index = fetch_catalog_index(&http, &origin).await.unwrap();
        let (conn, ver, _) = index.version("bad-cat", Some("1.0.0")).unwrap();
        let home = tempdir().unwrap();
        let err = install_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            conn,
            ver,
        )
        .await
        .expect_err(&format!("expected manifest with {block:?} to fail"));
        assert!(err.to_string().contains("categor"), "{err}");
        server.abort();
    }
}
