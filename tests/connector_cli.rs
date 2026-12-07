mod support;

use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use holon::config::{
    credential_store_path, set_credential_profile_at, ControlAuthMode, CredentialKind,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    process::Output,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use support::{spawn_server_with_config, TestConfig, TestConfigBuilder};
use tokio::{net::TcpListener, process::Command, time::timeout};

const PROFILE: &str = "fixture-connector-profile";
const UPSTREAM_TOKEN: &str = "fixture-upstream-token";
const CONTROL_TOKEN: &str = "fixture-control-token";
const STATIC_HEADER: &str = "x-fixture";
const STATIC_VALUE: &str = "non-secret-fixture";
const GRAPHQL_PRIVATE_DETAIL: &str = "synthetic upstream diagnostic";

async fn cli(home: &Path, args: &[&str], control_addr: Option<&str>) -> Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
    command
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .current_dir(home)
        .kill_on_drop(true)
        .args(args);
    if let Some(addr) = control_addr {
        command
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .env("HOLON_HTTP_ADDR", addr)
            .env("HOLON_CONTROL_AUTH_MODE", "required")
            .env("HOLON_CONTROL_TOKEN", CONTROL_TOKEN);
    }
    Ok(timeout(Duration::from_secs(10), command.output()).await??)
}

fn success(output: Output, step: &str) -> Result<Value> {
    // Keep diagnostics free of raw CLI output, even on failure.
    ensure!(output.status.success(), "{step} failed: {}", output.status);
    Ok(serde_json::from_slice(&output.stdout).with_context(|| format!("{step}: expected JSON"))?)
}

async fn edit(home: &Path, args: &[&str]) -> Result<Value> {
    let command = ["config", "connector"]
        .into_iter()
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    success(cli(home, &command, None).await?, args[0])
}

fn fixture_config() -> Result<TestConfig> {
    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    set_credential_profile_at(
        &credential_store_path(&config.config().home_dir),
        PROFILE,
        CredentialKind::BearerToken,
        UPSTREAM_TOKEN.into(),
    )?;
    Ok(config)
}

async fn sync(home: &Path) -> Result<()> {
    let result = edit(home, &["sync", "fixture"]).await?;
    assert_eq!(result["installations"][0]["synced"], true);
    Ok(())
}

async fn grant(home: &Path, tool: &str) -> Result<()> {
    edit(
        home,
        &[
            "grant",
            "--agent",
            "default",
            "--connector",
            "fixture",
            "--tool",
            tool,
        ],
    )
    .await?;
    Ok(())
}

async fn call(home: &Path, base: &str, tool: &str, args: &str) -> Result<Output> {
    let addr = base
        .strip_prefix("http://")
        .context("expected local HTTP base")?;
    cli(
        home,
        &[
            "connector",
            "call",
            "fixture",
            tool,
            "--agent",
            "default",
            "--args-json",
            args,
        ],
        Some(addr),
    )
    .await
}

fn call_data(output: Output) -> Result<Value> {
    let result = success(output, "connector call")?;
    assert_eq!(result["ok"], true);
    assert_eq!(result["is_error"], false);
    Ok(result["structured_content"]["data"].clone())
}

fn has_upstream_auth(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        == Some(UPSTREAM_TOKEN)
}

#[derive(Default)]
struct UpstreamHits {
    schema: AtomicUsize,
    operations: AtomicUsize,
}

impl UpstreamHits {
    fn snapshot(&self) -> (usize, usize) {
        (
            self.schema.load(Ordering::SeqCst),
            self.operations.load(Ordering::SeqCst),
        )
    }
}

async fn openapi_schema(
    State(hits): State<Arc<UpstreamHits>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    hits.schema.fetch_add(1, Ordering::SeqCst);
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key(STATIC_HEADER) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let responses = json!({"200": {"description": "OK"}});
    Ok(Json(json!({
        "openapi": "3.0.3",
        "info": {"title": "Fixture", "version": "1"},
        "paths": {
            "/echo": {"get": {
                "parameters": [
                    {"name": "label", "in": "query", "required": true, "schema": {"type": "string"}},
                    {"name": "count", "in": "query", "required": true, "schema": {"type": "integer"}}
                ],
                "responses": responses
            }},
            "/items/{item}": {"post": {
                "parameters": [
                    {"name": "item", "in": "path", "required": true, "schema": {"type": "string"}},
                    {"name": "limit", "in": "query", "required": true, "schema": {"type": "integer"}}
                ],
                "requestBody": {"required": true, "content": {"application/json": {
                    "schema": {"type": "object", "properties": {"active": {"type": "boolean"}}}
                }}},
                "responses": responses
            }},
            "/denied": {"get": {"responses": responses}}
        }
    })))
}

async fn echo(
    State(hits): State<Arc<UpstreamHits>>,
    headers: HeaderMap,
    Query(args): Query<HashMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    hits.operations.fetch_add(1, Ordering::SeqCst);
    if !has_openapi_headers(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(Json(json!({"arguments": args})))
}

async fn save_item(
    State(hits): State<Arc<UpstreamHits>>,
    headers: HeaderMap,
    AxumPath(item): AxumPath<String>,
    Query(args): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    hits.operations.fetch_add(1, Ordering::SeqCst);
    if !has_openapi_headers(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(Json(json!({"item": item, "query": args, "body": body})))
}

fn has_openapi_headers(headers: &HeaderMap) -> bool {
    has_upstream_auth(headers)
        && headers
            .get(STATIC_HEADER)
            .and_then(|value| value.to_str().ok())
            == Some(STATIC_VALUE)
}

#[tokio::test]
async fn openapi_connector_sync_grant_and_call() -> Result<()> {
    let hits = Arc::new(UpstreamHits::default());
    let router = Router::new()
        .route("/openapi.json", get(openapi_schema))
        .route("/echo", get(echo))
        .route("/items/{item}", post(save_item))
        .route(
            "/denied",
            get(|State(hits): State<Arc<UpstreamHits>>| async move {
                hits.operations.fetch_add(1, Ordering::SeqCst);
                StatusCode::NO_CONTENT
            }),
        )
        .with_state(hits.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream = format!("http://{}", listener.local_addr()?);
    let mock = tokio::spawn(async move { axum::serve(listener, router).await });

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    edit(
        home,
        &[
            "add",
            "fixture",
            "--openapi",
            &upstream,
            "--schema-url",
            &format!("{upstream}/openapi.json"),
            "--header",
            &format!("{STATIC_HEADER}={STATIC_VALUE}"),
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    sync(home).await?;
    assert!(hits.snapshot().0 > 0, "sync did not fetch the schema");
    assert_eq!(hits.snapshot().1, 0, "sync called an operation");

    check_catalog(
        home,
        "openapi",
        &["get:/echo", "get:/denied", "post:/items/{item}"],
    )?;
    grant(home, "get:/echo").await?;
    grant(home, "post:/items/{item}").await?;

    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let before_denied = hits.snapshot();
    let denied = call(home, &base, "get:/denied", "{}").await?;
    assert!(!denied.status.success(), "ungranted tool call succeeded");
    let diagnostic = String::from_utf8_lossy(&denied.stderr);
    assert!(
        diagnostic.contains("HTTP 403") && diagnostic.contains("mcp_grant_denied"),
        "expected the control API's tool grant denial"
    );
    assert_eq!(
        hits.snapshot(),
        before_denied,
        "ungranted call reached upstream"
    );

    let echo = call_data(
        call(
            home,
            &base,
            "get:/echo",
            r#"{"label":"hello world","count":3}"#,
        )
        .await?,
    )?;
    assert!(
        echo["arguments"] == json!({"label": "hello world", "count": "3"}),
        "unexpected upstream arguments in connector result"
    );
    let saved = call_data(
        call(
            home,
            &base,
            "post:/items/{item}",
            r#"{"item":"sample","limit":2,"body":{"active":true}}"#,
        )
        .await?,
    )?;
    assert_eq!(
        saved,
        json!({"item": "sample", "query": {"limit": "2"}, "body": {"active": true}})
    );
    assert_eq!(hits.snapshot().1, 2, "expected two upstream operations");
    mock.abort();
    Ok(())
}

async fn graphql(
    State(hits): State<Arc<UpstreamHits>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    if !has_upstream_auth(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let query = body["query"].as_str().ok_or(StatusCode::BAD_REQUEST)?;
    if query.contains("__schema") {
        hits.schema.fetch_add(1, Ordering::SeqCst);
        let field = |name| {
            let string = json!({"kind": "SCALAR", "name": "String"});
            json!({"name": name, "type": string, "args": [{"name": "message", "type": string}]})
        };
        return Ok(Json(json!({"data": {"__schema": {
            "queryType": {"name": "Query", "fields": [field("echo")]},
            "mutationType": {"name": "Mutation", "fields": [field("save")]},
            "types": [],
        }}})));
    }
    hits.operations.fetch_add(1, Ordering::SeqCst);
    let vars = &body["variables"];
    if query.starts_with("query ") && query.contains("echo(message: $message)") {
        if vars == &json!({"message": "error"}) {
            return Ok(Json(
                json!({"errors": [{"message": GRAPHQL_PRIVATE_DETAIL}]}),
            ));
        }
        if vars == &json!({"message": "hello world"}) {
            return Ok(Json(json!({"data": {"echo": vars["message"]}})));
        }
    }
    if query.starts_with("mutation ")
        && query.contains("save(message: $message)")
        && vars == &json!({"message": "updated"})
    {
        return Ok(Json(json!({"data": {"save": vars["message"]}})));
    }
    Err(StatusCode::BAD_REQUEST)
}

#[tokio::test]
async fn graphql_connector_sync_grant_and_call() -> Result<()> {
    let hits = Arc::new(UpstreamHits::default());
    let router = Router::new()
        .route("/graphql", post(graphql))
        .with_state(hits.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/graphql", listener.local_addr()?);
    let mock = tokio::spawn(async move { axum::serve(listener, router).await });

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    edit(
        home,
        &[
            "add",
            "fixture",
            "--graphql",
            &endpoint,
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    sync(home).await?;
    assert!(hits.snapshot().0 > 0, "sync did not introspect GraphQL");
    assert_eq!(hits.snapshot().1, 0, "sync called an operation");
    check_catalog(home, "graphql", &["query/echo", "mutation/save"])?;
    grant(home, "query/echo").await?;
    grant(home, "mutation/save").await?;

    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let echo = call_data(call(home, &base, "query/echo", r#"{"message":"hello world"}"#).await?)?;
    assert_eq!(echo, json!({"echo": "hello world"}));
    let saved = call_data(call(home, &base, "mutation/save", r#"{"message":"updated"}"#).await?)?;
    assert_eq!(saved, json!({"save": "updated"}));
    assert_eq!(hits.snapshot().1, 2, "expected a query and a mutation");

    let error = call(home, &base, "query/echo", r#"{"message":"error"}"#).await?;
    assert!(
        !error.status.success(),
        "GraphQL error was reported as success"
    );
    let diagnostic = String::from_utf8_lossy(&error.stderr);
    assert!(
        diagnostic.contains("HTTP 502") && diagnostic.contains("mcp_transport_error"),
        "expected the control API's sanitized transport error"
    );
    for stream in [&error.stdout, &error.stderr] {
        let text = String::from_utf8_lossy(stream);
        check_no_credential_material(&text)?;
        assert!(
            !text.contains(GRAPHQL_PRIVATE_DETAIL),
            "CLI output contains the upstream diagnostic"
        );
    }
    assert_eq!(hits.snapshot().1, 3, "error did not come from upstream");
    mock.abort();
    Ok(())
}

async fn openrpc_schema(
    State(hits): State<Arc<UpstreamHits>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(StatusCode::BAD_REQUEST);
    }
    hits.schema.fetch_add(1, Ordering::SeqCst);
    Ok(Json(json!({
        "openrpc": "1.2.6",
        "info": {"title": "Fixture", "version": "1"},
        "servers": [{"url": "/rpc"}],
        "methods": [{
            "name": "echo",
            "paramStructure": "by-name",
            "params": [
                {"name": "message", "required": true, "schema": {"type": "string"}},
                {"name": "options", "required": true, "schema": {
                    "type": "object", "properties": {"count": {"type": "integer"}}
                }}
            ],
            "result": {"name": "echoed", "schema": {"type": "object"}}
        }]
    })))
}

async fn jsonrpc(
    State(hits): State<Arc<UpstreamHits>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    if !has_upstream_auth(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    hits.operations.fetch_add(1, Ordering::SeqCst);
    if body["jsonrpc"] != "2.0" || body["method"] != "echo" || body["id"].is_null() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Json(
        json!({"jsonrpc": "2.0", "id": body["id"], "result": body["params"]}),
    ))
}

#[tokio::test]
async fn openrpc_connector_sync_grant_and_call() -> Result<()> {
    let hits = Arc::new(UpstreamHits::default());
    let router = Router::new()
        .route("/openrpc.json", get(openrpc_schema))
        .route("/rpc", post(jsonrpc))
        .with_state(hits.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream = format!("http://{}", listener.local_addr()?);
    let mock = tokio::spawn(async move { axum::serve(listener, router).await });

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    edit(
        home,
        &[
            "add",
            "fixture",
            "--jsonrpc",
            &format!("{upstream}/rpc"),
            "--schema-url",
            &format!("{upstream}/openrpc.json"),
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    sync(home).await?;
    let (schema_requests, operations) = hits.snapshot();
    assert!(
        schema_requests > 0,
        "sync did not fetch the anonymous schema"
    );
    assert_eq!(operations, 0, "sync called a JSON-RPC method");
    check_catalog(home, "jsonrpc", &["echo"])?;
    grant(home, "echo").await?;

    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let echo = call_data(
        call(
            home,
            &base,
            "echo",
            r#"{"message":"hello world","options":{"count":3}}"#,
        )
        .await?,
    )?;
    assert_eq!(
        echo,
        json!({"message": "hello world", "options": {"count": 3}})
    );
    assert_eq!(
        hits.snapshot().1,
        1,
        "expected one authenticated JSON-RPC call"
    );
    mock.abort();
    Ok(())
}

fn check_catalog(home: &Path, transport: &str, names: &[&str]) -> Result<()> {
    let catalog = home.join("connectors/fixture");
    let manifest = read_catalog_file(&catalog.join("manifest.json"))?;
    let manifest: Value = serde_json::from_str(&manifest)?;
    assert_eq!(manifest["transport"], transport);
    let index = read_catalog_file(&catalog.join("index.md"))?;
    let entries = manifest["tools"]
        .as_array()
        .context("missing manifest tools")?;
    for &name in names {
        assert!(index.contains(name));
        let entry = entries
            .iter()
            .find(|entry| entry["name"] == name)
            .context("missing tool entry")?;
        let file = entry["file"].as_str().context("missing tool filename")?;
        let tool: Value =
            serde_json::from_str(&read_catalog_file(&catalog.join("tools").join(file))?)?;
        assert_eq!(tool["name"], name);
    }
    Ok(())
}

fn read_catalog_file(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path)?;
    check_no_credential_material(&text)?;
    Ok(text)
}

fn check_no_credential_material(text: &str) -> Result<()> {
    ensure!(
        [PROFILE, UPSTREAM_TOKEN, CONTROL_TOKEN]
            .into_iter()
            .all(|marker| !text.contains(marker)),
        "catalog or CLI output contains credential material"
    );
    Ok(())
}
