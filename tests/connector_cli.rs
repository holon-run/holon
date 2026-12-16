mod support;

use anyhow::{ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use holon::config::{
    credential_store_path, set_credential_profile_at, ControlAuthMode, CredentialKind,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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

enum Control<'a> {
    Authenticated(&'a str),
    Anonymous(&'a str),
}

async fn cli(home: &Path, args: &[&str], control: Option<Control<'_>>) -> Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
    command
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .current_dir(home)
        .kill_on_drop(true)
        .args(args);
    if let Some(control) = control {
        let base = match control {
            Control::Authenticated(base) | Control::Anonymous(base) => base,
        };
        let addr = base
            .strip_prefix("http://")
            .context("expected local HTTP base")?;
        command
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .env("HOLON_HTTP_ADDR", addr);
        if matches!(control, Control::Authenticated(_)) {
            command
                .env("HOLON_CONTROL_AUTH_MODE", "required")
                .env("HOLON_CONTROL_TOKEN", CONTROL_TOKEN);
        }
    }
    Ok(timeout(Duration::from_secs(10), command.output()).await??)
}

fn success(output: Output, step: &str) -> Result<Value> {
    // Keep diagnostics free of raw CLI output, even on failure.
    ensure!(output.status.success(), "{step} failed: {}", output.status);
    Ok(serde_json::from_slice(&output.stdout).with_context(|| format!("{step}: expected JSON"))?)
}

async fn edit(home: &Path, base: &str, args: &[&str]) -> Result<Value> {
    let command = ["config", "connector"]
        .into_iter()
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    success(
        cli(home, &command, Some(Control::Authenticated(base))).await?,
        args[0],
    )
}

#[tokio::test]
async fn config_connector_json_uses_connector_id() -> Result<()> {
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let schema = home.join("fixture.openapi.json");
    let schema_path = schema.to_str().context("test schema path must be UTF-8")?;
    let connector_id = "demo-connector";
    let added = edit(
        home,
        &base,
        &[
            "add",
            connector_id,
            "--openapi",
            "https://example.test",
            "--schema-url",
            schema_path,
        ],
    )
    .await?;
    assert_eq!(added["connector_id"], connector_id);
    assert!(added.get("installation_id").is_none());
    assert_eq!(
        edit(home, &base, &["list"]).await?,
        json!({ "instances": [added] })
    );

    let target = ["--agent", "demo-agent", "--connector", connector_id];
    let bound = edit(home, &base, &[&["bind"], target.as_slice()].concat()).await?;
    assert_eq!(
        bound,
        json!({ "agent_id": "demo-agent", "connector_id": connector_id, "bound": true })
    );
    let mut bound_instance = added.clone();
    bound_instance["binding_count"] = json!(1);
    assert_eq!(
        edit(home, &base, &["show", connector_id]).await?,
        json!({
            "instance": bound_instance,
            "definition": {
                "enabled": true,
                "transport": "openapi",
                "url": "https://example.test",
                "schema_url": schema_path,
            },
            "bindings": [{ "agent_id": "demo-agent", "tools": ["*"], "events": [] }],
        })
    );

    let disabled = edit(home, &base, &["disable", connector_id]).await?;
    assert_eq!(disabled["connector_id"], connector_id);
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["binding_count"], 1);
    assert!(disabled.get("installation_id").is_none());
    assert_eq!(
        edit(home, &base, &["sync"]).await?,
        json!({ "instances": [] })
    );
    let enabled = edit(home, &base, &["enable", connector_id]).await?;
    assert_eq!(enabled, bound_instance);

    // Both sync outcomes identify the connector, without contacting any server.
    assert_eq!(
        edit(home, &base, &["sync", connector_id]).await?,
        json!({ "instances": [{ "connector_id": connector_id, "synced": false }] })
    );
    fs::write(
        schema,
        serde_json::to_vec(&json!({
            "openapi": "3.0.3",
            "info": { "title": "Config connector fixture", "version": "1.0.0" },
            "paths": { "/ping": { "get": { "responses": { "200": { "description": "OK" } } } } },
        }))?,
    )?;
    assert_eq!(
        edit(home, &base, &["sync", connector_id]).await?,
        json!({ "instances": [{ "connector_id": connector_id, "synced": true }] })
    );

    assert_eq!(
        edit(home, &base, &[&["unbind"], target.as_slice()].concat()).await?,
        json!({ "agent_id": "demo-agent", "connector_id": connector_id, "unbound": true })
    );
    assert_eq!(
        edit(home, &base, &["remove", connector_id]).await?,
        json!({ "connector_id": connector_id, "removed": true, "removed_bindings": 0 })
    );
    Ok(())
}

#[tokio::test]
async fn config_connector_diagnostics_name_connectors() -> Result<()> {
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let prefix = ["config", "connector"];
    for (args, diagnostic) in [
        (vec!["show", "bad id"], "invalid connector ID"),
        (vec!["show", "missing"], "unknown connector 'missing'"),
        (
            vec!["unbind", "--agent", "demo-agent", "--connector", "missing"],
            "unknown connector 'missing'",
        ),
        (
            vec![
                "add",
                "demo-connector",
                "--mcp-stdio",
                "fixture",
                "--exclusive-key",
                " ",
            ],
            "connector 'demo-connector' contains invalid exclusive_key",
        ),
    ] {
        let output = cli(
            home,
            &[prefix.as_slice(), args.as_slice()].concat(),
            Some(Control::Authenticated(&base)),
        )
        .await?;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic));
    }

    let output = cli(home, &["config", "connector", "--help"], None).await?;
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("`connector_id`"));
    Ok(())
}

#[tokio::test]
async fn anonymous_shared_connector_write_follows_control_admission() -> Result<()> {
    for required in [false, true] {
        let builder = TestConfigBuilder::new();
        let config = if required {
            builder
                .with_control_auth_mode(ControlAuthMode::Required)
                .with_control_token(CONTROL_TOKEN)
        } else {
            builder
        }
        .build();
        let home = &config.config().home_dir;
        let path = home.join("config.json");
        fs::write(&path, b"{}\n")?;
        let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
        let before = fs::read(&path)?;
        let output = cli(
            home,
            &[
                "config",
                "connector",
                "add",
                "demo",
                "--openapi",
                "https://example.test",
            ],
            Some(Control::Anonymous(&base)),
        )
        .await?;
        if required {
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("HTTP 401"));
            assert_eq!(fs::read(&path)?, before);
        } else {
            assert_eq!(success(output, "add")?["connector_id"], "demo");
            let persisted: Value = serde_json::from_slice(&fs::read(&path)?)?;
            assert!(persisted["connectors"]["instances"]["demo"].is_object());
        }
    }
    Ok(())
}

#[tokio::test]
async fn unreachable_daemon_fails_the_write_without_local_side_effects() -> Result<()> {
    // Bind a TCP listener and immediately drop it so the port refuses
    // connections, standing in for a stopped daemon.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let dead_addr = format!("http://{}", listener.local_addr()?);
    drop(listener);

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let path = home.join("config.json");
    fs::write(&path, b"{}\n")?;
    let before = fs::read(&path)?;

    let output = cli(
        home,
        &[
            "config",
            "connector",
            "add",
            "demo",
            "--openapi",
            "https://example.test",
        ],
        Some(Control::Authenticated(&dead_addr)),
    )
    .await?;
    assert!(
        !output.status.success(),
        "write must fail with a stopped daemon"
    );
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("failed") || diagnostic.contains("refused"),
        "expected a transport failure diagnostic, got: {diagnostic}"
    );
    assert_eq!(
        fs::read(&path)?,
        before,
        "no local config change and no queued deferred write"
    );

    // The same home accepts the write once a daemon is reachable again, and
    // the earlier failure left no delayed state behind.
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let before_retry = edit(home, &base, &["list"]).await?;
    assert_eq!(
        before_retry["instances"].as_array().map(Vec::len),
        Some(0),
        "starting the daemon must not replay the failed write"
    );
    let added = edit(
        home,
        &base,
        &["add", "demo", "--openapi", "https://example.test"],
    )
    .await?;
    assert_eq!(added["connector_id"], "demo");
    let listed = edit(home, &base, &["list"]).await?;
    assert_eq!(listed["instances"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[tokio::test]
async fn bind_migrates_config_and_unbind_invalidates_only_affected_indexes() -> Result<()> {
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let path = home.join("config.json");
    fs::write(
        &path,
        serde_json::to_vec(&json!({
            "connectors": {
                "installations": {
                    "demo": { "transport": "streamable_http", "url": "https://example.test/mcp" }
                },
                "grants": [{ "agent_id": "reader", "connector_id": "demo", "tools": ["list", "get"] }]
            }
        }))?,
    )?;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    fn bind(agent: &str) -> [&str; 5] {
        ["bind", "--agent", agent, "--connector", "demo"]
    }
    fn unbind(agent: &str) -> [&str; 5] {
        ["unbind", "--agent", agent, "--connector", "demo"]
    }

    edit(home, &base, &bind("writer")).await?;
    let event = bind("events");
    edit(
        home,
        &base,
        &[
            event.as_slice(),
            &["--event", "changed", "--allow-arg", "repo=demo"],
        ]
        .concat(),
    )
    .await?;
    let shown = edit(home, &base, &["show", "demo"]).await?;
    let for_agent = |agent: &str| {
        shown["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent_id"] == agent)
            .unwrap()
    };
    assert_eq!(for_agent("writer")["tools"], json!(["*"]));
    assert_eq!(for_agent("events")["tools"], json!([]));
    assert_eq!(
        for_agent("events")["events"][0]["allowed_argument_keys"],
        json!(["repo"])
    );
    assert!(shown.get("grants").is_none());
    let persisted: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let connectors = &persisted["connectors"];
    assert_eq!(
        connectors["instances"]["demo"]["transport"],
        "streamable_http"
    );
    assert_eq!(connectors["bindings"].as_array().unwrap().len(), 3);
    assert!(connectors.get("installations").is_none());
    assert!(connectors.get("grants").is_none());

    let index = |agent, connector| {
        home.join("agents")
            .join(agent)
            .join(".holon/connectors")
            .join(connector)
            .join("index.md")
    };
    let reader = index("reader", "demo");
    let writer = index("writer", "demo");
    let other = index("reader", "other");
    for file in [&reader, &writer, &other] {
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, "cached catalog")?;
    }

    let command = unbind("reader");
    let args = [command.as_slice(), &["--tool", "list"]].concat();
    // A non-overlapping wildcard event can be removed for every agent.
    let wildcard = bind("*");
    edit(
        home,
        &base,
        &[wildcard.as_slice(), &["--event", "global"]].concat(),
    )
    .await?;
    edit(home, &base, &unbind("*")).await?;
    assert!(!reader.exists());
    assert!(!writer.exists());
    assert!(other.exists());
    fs::write(&reader, "rebuilt catalog")?;
    edit(home, &base, &args).await?;
    assert!(!reader.exists());
    let remaining = edit(home, &base, &["show", "demo"]).await?;
    assert!(remaining["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| { row["agent_id"] == "reader" && row["tools"] == json!(["get"]) }));

    let command = unbind("events");
    edit(
        home,
        &base,
        &[command.as_slice(), &["--event", "changed"]].concat(),
    )
    .await?;
    fs::write(&writer, "rebuilt catalog")?;
    edit(home, &base, &unbind("writer")).await?;
    assert!(!writer.exists());
    assert!(other.exists());
    let remaining = edit(home, &base, &["show", "demo"]).await?;
    assert_eq!(remaining["bindings"].as_array().unwrap().len(), 1);

    // Wildcard coverage prevents unbinding and must not invalidate any index.
    edit(home, &base, &bind("*")).await?;
    fs::write(&reader, "rebuilt catalog")?;
    let args = [unbind("reader").as_slice(), &["--tool", "get"]].concat();
    let before = fs::read(&path)?;
    assert!(edit(home, &base, &args).await.is_err());
    assert_eq!(fs::read(&path)?, before);
    assert!(reader.exists());
    Ok(())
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

async fn sync(home: &Path, base: &str) -> Result<()> {
    let result = edit(home, base, &["sync", "fixture"]).await?;
    assert_eq!(result["instances"][0]["synced"], true);
    Ok(())
}

async fn grant(home: &Path, base: &str, tool: &str) -> Result<()> {
    edit(
        home,
        base,
        &[
            "bind",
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
        Some(Control::Authenticated(base)),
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
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    edit(
        home,
        &base,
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
    sync(home, &base).await?;
    assert!(hits.snapshot().0 > 0, "sync did not fetch the schema");
    assert_eq!(hits.snapshot().1, 0, "sync called an operation");

    check_catalog(
        home,
        "openapi",
        &["get:/echo", "get:/denied", "post:/items/{item}"],
    )?;
    let before = hits.snapshot();
    let unbound = call(home, &base, "get:/echo", "{}").await?;
    assert!(!unbound.status.success());
    assert!(String::from_utf8_lossy(&unbound.stderr).contains("mcp_grant_denied"));
    assert_eq!(hits.snapshot(), before, "unbound call contacted upstream");

    grant(home, &base, "get:/echo").await?;
    grant(home, &base, "post:/items/{item}").await?;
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
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    edit(
        home,
        &base,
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
    sync(home, &base).await?;
    assert!(hits.snapshot().0 > 0, "sync did not introspect GraphQL");
    assert_eq!(hits.snapshot().1, 0, "sync called an operation");
    check_catalog(home, "graphql", &["query/echo", "mutation/save"])?;
    grant(home, &base, "query/echo").await?;
    grant(home, &base, "mutation/save").await?;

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
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    edit(
        home,
        &base,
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
    sync(home, &base).await?;
    let (schema_requests, operations) = hits.snapshot();
    assert!(
        schema_requests > 0,
        "sync did not fetch the anonymous schema"
    );
    assert_eq!(operations, 0, "sync called a JSON-RPC method");
    check_catalog(home, "jsonrpc", &["echo"])?;
    grant(home, &base, "echo").await?;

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
    assert_eq!(manifest["connector_id"], "fixture");
    assert!(manifest.get("installation_id").is_none());
    assert_eq!(manifest["transport"], transport);
    let index = read_catalog_file(&catalog.join("index.md"))?;
    assert!(index.contains("holon connector call <connector_id> <tool_name> --args-stdin"));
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

/// Stage-2 package fixture: the pinned Billing OpenAPI package.
const BILLING_FILES: &[(&str, &[u8])] = &[
    (
        "connector.yaml",
        include_bytes!("../connectors/billing/1.0.0/connector.yaml"),
    ),
    (
        "openapi.yaml",
        include_bytes!("../connectors/billing/1.0.0/openapi.yaml"),
    ),
    (
        "README.md",
        include_bytes!("../connectors/billing/1.0.0/README.md"),
    ),
];

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Serve the stage-1 catalog contract for one pinned Billing version.
/// Returns the origin URL, a request counter, and the server task.
async fn serve_billing_catalog() -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)>
{
    let files = BILLING_FILES
        .iter()
        .map(|(name, bytes)| {
            json!({
                "path": format!("billing/1.0.0/{name}"),
                "bytes": bytes.len(),
                "sha256": sha256_hex(bytes),
            })
        })
        .collect::<Vec<_>>();
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [{
            "id": "billing",
            "name": "Billing",
            "summary": "Example billing service.",
            "versions": [{
                "version": "1.0.0",
                "protocol": "openapi3",
                "baseUrl": "https://api.billing.example.com",
                "auth": {"type": "bearer"},
                "requires": {"capabilities": ["http", "openapi3"]},
                "files": files,
                "operations": [{
                    "method": "GET",
                    "path": "/invoices",
                    "operationId": "listInvoices",
                }],
            }],
        }],
    });
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_index = counter.clone();
    let index = Arc::new(index);
    let mut router = Router::new().route(
        "/connectors/index.json",
        get(move || {
            let counter = counter_for_index.clone();
            let index = index.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Json((*index).clone())
            }
        }),
    );
    for &(name, bytes) in BILLING_FILES {
        let counter_for_file = counter.clone();
        router = router.route(
            &format!("/connectors/billing/1.0.0/{name}"),
            get(move || {
                let counter = counter_for_file.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Bytes::from_static(bytes)
                }
            }),
        );
    }
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((origin, counter, server))
}

/// Acceptance: the same Billing package is installed, configured, and bound
/// through `holon config connector`.
#[tokio::test]
async fn config_connector_package_install_configure_and_bind_from_cli() -> Result<()> {
    let (origin, counter, catalog) = serve_billing_catalog().await?;
    std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", &origin);

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;

    let installed = edit(home, &base, &["install", "billing", "--version", "1.0.0"]).await?;
    assert_eq!(installed["id"], "billing");
    assert_eq!(installed["version"], "1.0.0");
    assert_eq!(installed["outcome"], "installed");
    let fetched = counter.load(Ordering::SeqCst);
    assert!(
        fetched > BILLING_FILES.len(),
        "install did not fetch the catalog package"
    );

    // The verified copy and its lock live in the package store.
    let package_dir = home.join("connector-packages/official/billing/1.0.0");
    for &(name, bytes) in BILLING_FILES {
        assert_eq!(std::fs::read(package_dir.join(name))?, bytes, "{name}");
    }
    assert!(package_dir.join("package-lock.json").exists());

    // Listing installed packages stays local.
    let listed = edit(home, &base, &["installed"]).await?;
    assert_eq!(listed["packages"][0]["id"], "billing");
    assert_eq!(listed["packages"][0]["version"], "1.0.0");
    assert_eq!(counter.load(Ordering::SeqCst), fetched);

    // Installation is independent of credentials; configuring bearer auth is not.
    let missing = cli(
        home,
        &[
            "config",
            "connector",
            "add",
            "billing",
            "--package",
            "billing@1.0.0",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("bearer"));

    let added = edit(
        home,
        &base,
        &[
            "add",
            "billing",
            "--package",
            "billing@1.0.0",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    assert_eq!(added["connector_id"], "billing");
    assert_eq!(added["transport"], "package");

    // Bind the instance to one agent explicitly.
    let bound = edit(
        home,
        &base,
        &["bind", "--agent", "demo-agent", "--connector", "billing"],
    )
    .await?;
    assert_eq!(bound["agent_id"], "demo-agent");
    assert_eq!(bound["bound"], true);

    std::env::remove_var("HOLON_CONNECTOR_CATALOG_ORIGIN");
    catalog.abort();
    Ok(())
}
