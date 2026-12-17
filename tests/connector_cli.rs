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
use tokio::io::AsyncWriteExt;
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

const BILLING_V2_FILES: &[(&str, &[u8])] = &[
    (
        "connector.yaml",
        include_bytes!("../connectors/billing/2.0.0/connector.yaml"),
    ),
    (
        "openapi.yaml",
        include_bytes!("../connectors/billing/2.0.0/openapi.yaml"),
    ),
    (
        "README.md",
        include_bytes!("../connectors/billing/2.0.0/README.md"),
    ),
];

/// Serializes tests that set HOLON_CONNECTOR_CATALOG_ORIGIN in-process.
static CATALOG_ORIGIN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn billing_version_entry(
    version: &str,
    files: &[(&str, &[u8])],
    base_url: &str,
    operations: Value,
) -> Value {
    json!({
        "version": version,
        "baseUrl": base_url,
        "auth": {"type": "bearer"},
        "requires": {"capabilities": ["http", "openapi3"]},
        "files": files.iter().map(|(name, bytes)| json!({
            "path": format!("billing/{version}/{name}"),
            "bytes": bytes.len(),
            "sha256": sha256_hex(bytes),
        })).collect::<Vec<_>>(),
        "operations": operations,
    })
}

/// Serve the stage-1 catalog contract for one pinned Billing version.
/// Returns the origin URL, a request counter, and the server task.
async fn serve_billing_catalog() -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)>
{
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [{
            "id": "billing",
            "name": "Billing",
            "summary": "Example billing service.",
            "protocol": "openapi3",
            "versions": [
                billing_version_entry("1.0.0", BILLING_FILES, "https://api.billing.example.com", json!([
                    {"method": "GET", "path": "/invoices", "operationId": "listInvoices"},
                ])),
                billing_version_entry("2.0.0", BILLING_V2_FILES, "https://api.billing-v2.example.com", json!([
                    {"method": "GET", "path": "/invoices", "operationId": "listInvoices"},
                    {"method": "POST", "path": "/invoices", "operationId": "createInvoice"},
                ])),
            ],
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
    for (version, files) in [("1.0.0", BILLING_FILES), ("2.0.0", BILLING_V2_FILES)] {
        for &(name, bytes) in files {
            let counter_for_file = counter.clone();
            router = router.route(
                &format!("/connectors/billing/{version}/{name}"),
                get(move || {
                    let counter = counter_for_file.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Bytes::from_static(bytes)
                    }
                }),
            );
        }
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
    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;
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

// ---------------------------------------------------------------------------
// Stage 3 (#5455): custom import, local versions, and secret-free export
// ---------------------------------------------------------------------------

const CUSTOM_DOC: &str = include_str!("../connectors/billing/1.0.0/openapi.yaml");
const CUSTOM_V2_DOC: &str = include_str!("../connectors/billing/2.0.0/openapi.yaml");

/// Run one `config connector` command with the document piped on stdin
/// (the paste import entrance).
async fn edit_with_stdin(home: &Path, base: &str, args: &[&str], document: &str) -> Result<Value> {
    let command = ["config", "connector"]
        .into_iter()
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    let addr = base
        .strip_prefix("http://")
        .context("expected local HTTP base")?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_holon"))
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .current_dir(home)
        .kill_on_drop(true)
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env("HOLON_HTTP_ADDR", addr)
        .env("HOLON_CONTROL_AUTH_MODE", "required")
        .env("HOLON_CONTROL_TOKEN", CONTROL_TOKEN)
        .args(&command)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(document.as_bytes()).await?;
    }
    let output = timeout(Duration::from_secs(10), child.wait_with_output()).await??;
    success(output, args[0])
}

/// Serve the custom OpenAPI document for URL imports; returns the origin
/// URL, a request counter, and the server task. `/redirect` answers with a
/// redirect so tests can prove it is never followed.
async fn serve_custom_document() -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)>
{
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_doc = counter.clone();
    let router = Router::new()
        .route(
            "/openapi.yaml",
            get(move || {
                let counter = counter_for_doc.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    CUSTOM_DOC
                }
            }),
        )
        .route(
            "/redirect",
            get(|| async { axum::response::Redirect::to("/openapi.yaml") }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((origin, counter, server))
}

/// Acceptance group 1: all three entrances import, list, and configure a
/// local version; illegal references, over-limit documents, redirects, and
/// outbound rejections fail without residue, credential leaks, or persisted
/// sensitive URL parameters.
#[tokio::test]
async fn config_connector_imports_custom_package_from_file_paste_and_url() -> Result<()> {
    let (origin, counter, doc_server) = serve_custom_document().await?;
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;

    // File entrance.
    let source_file = home.join("billing-openapi.yaml");
    fs::write(&source_file, CUSTOM_DOC)?;
    let imported = edit(
        home,
        &base,
        &[
            "import",
            "billing-custom",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--file",
            source_file.to_str().context("utf-8 path")?,
        ],
    )
    .await?;
    assert_eq!(imported["source"], "custom");
    assert_eq!(imported["id"], "billing-custom");
    assert_eq!(imported["version"], "1.0.0");
    assert_eq!(imported["outcome"], "installed");
    assert_eq!(imported["auth_type"], "bearer");

    // Paste entrance (stdin): the same content re-imports as a no-op.
    let repeat = edit_with_stdin(
        home,
        &base,
        &[
            "import",
            "billing-custom",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--stdin",
        ],
        CUSTOM_DOC,
    )
    .await?;
    assert_eq!(repeat["outcome"], "already_present");

    // URL entrance carrying a sensitive query parameter: the parameter is
    // used for the fetch only and never lands on disk.
    let url = format!("{origin}/openapi.yaml?token=seekrit");
    let from_url = edit(
        home,
        &base,
        &[
            "import",
            "billing-url",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--url",
            &url,
        ],
    )
    .await?;
    assert_eq!(from_url["outcome"], "installed");
    let lock_text = fs::read_to_string(
        home.join("connector-packages/custom/billing-url/1.0.0/package-lock.json"),
    )?;
    check_no_credential_material(&lock_text)?;
    assert!(
        !lock_text.contains("seekrit"),
        "sensitive URL params persisted"
    );

    // Listing shows both custom entries.
    let listed = edit(home, &base, &["installed"]).await?;
    let rows = listed["packages"].as_array().context("packages array")?;
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["source"], "custom");
    }

    // A document with an external reference is rejected with its position,
    // and the failed import leaves no half-finished package.
    let broken = CUSTOM_DOC.replace(
        "                  type: object",
        "                  $ref: 'https://schemas.example.com/invoice.json'",
    );
    let broken_file = home.join("broken-openapi.yaml");
    fs::write(&broken_file, &broken)?;
    let output = cli(
        home,
        &[
            "config",
            "connector",
            "import",
            "billing-broken",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--file",
            broken_file.to_str().context("utf-8 path")?,
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!output.status.success(), "external reference accepted");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("external reference"), "{stderr}");
    assert!(
        !home
            .join("connector-packages/custom/billing-broken")
            .exists(),
        "failed import left residue"
    );

    // An over-limit document is rejected.
    let mut oversized = vec![b' '; 33 * 1024 * 1024];
    oversized[..CUSTOM_DOC.len()].copy_from_slice(CUSTOM_DOC.as_bytes());
    let oversized_file = home.join("oversized-openapi.yaml");
    fs::write(&oversized_file, &oversized)?;
    let output = cli(
        home,
        &[
            "config",
            "connector",
            "import",
            "billing-oversized",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--file",
            oversized_file.to_str().context("utf-8 path")?,
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!output.status.success(), "over-limit document accepted");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("exceeds the"), "{stderr}");

    // Redirects are never followed, and non-loopback plain HTTP is refused.
    let redirect_url = format!("{origin}/redirect");
    let output = cli(
        home,
        &[
            "config",
            "connector",
            "import",
            "billing-redirect",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--url",
            &redirect_url,
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!output.status.success(), "redirect followed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("redirect"), "{stderr}");
    let output = cli(
        home,
        &[
            "config",
            "connector",
            "import",
            "billing-outbound",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--url",
            "http://10.0.0.1/openapi.yaml",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!output.status.success(), "plain HTTP accepted");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("HTTPS"), "{stderr}");

    // Configuring the local version: instance, credential, explicit binding.
    let added = edit(
        home,
        &base,
        &[
            "add",
            "billing-custom",
            "--package",
            "billing-custom@1.0.0",
            "--source",
            "custom",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    assert_eq!(added["connector_id"], "billing-custom");
    assert_eq!(added["transport"], "package");
    let bound = edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "demo-agent",
            "--connector",
            "billing-custom",
        ],
    )
    .await?;
    assert_eq!(bound["bound"], true);
    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "exactly one source fetch"
    );

    doc_server.abort();
    Ok(())
}

/// Acceptance group 2: after the source stops, the cache is cleared, and the
/// daemon restarts, the bound custom tools still load with zero requests to
/// the source; a corrupted local copy reports an error without falling back.
#[tokio::test]
async fn config_connector_custom_package_loads_offline_without_falling_back() -> Result<()> {
    let (origin, counter, doc_server) = serve_custom_document().await?;
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    let url = format!("{origin}/openapi.yaml");
    edit(
        home,
        &base,
        &[
            "import",
            "billing-custom",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--url",
            &url,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "add",
            "billing-custom",
            "--package",
            "billing-custom@1.0.0",
            "--source",
            "custom",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "demo-agent",
            "--connector",
            "billing-custom",
        ],
    )
    .await?;
    let synced = edit(home, &base, &["sync", "billing-custom"]).await?;
    assert_eq!(synced["instances"][0]["synced"], true);
    let show = edit(home, &base, &["show", "billing-custom"]).await?;
    assert_eq!(show["instance"]["cached_tool_count"], 1);
    let requests = counter.load(Ordering::SeqCst);
    assert!(requests >= 1);

    // Stop the import URL, clear the regenerable cache, restart the daemon.
    doc_server.abort();
    let _ = doc_server.await;
    fs::remove_dir_all(home.join("connectors/billing-custom"))?;
    // The test helper re-inits the (disposable) workspace on spawn; the
    // connector state that must survive the restart lives in HOLON_HOME.
    fs::remove_dir_all(config.config().workspace_dir.clone())?;
    server.abort();
    let (_host, base2, _server2) = spawn_server_with_config(config.config().clone()).await?;

    // The bound tool still loads with zero requests to the dead source.
    let synced = edit(home, &base2, &["sync", "billing-custom"]).await?;
    assert_eq!(synced["instances"][0]["synced"], true);
    let show = edit(home, &base2, &["show", "billing-custom"]).await?;
    assert_eq!(show["instance"]["cached_tool_count"], 1);
    assert_eq!(
        counter.load(Ordering::SeqCst),
        requests,
        "the stopped source was contacted"
    );

    // A corrupted local copy is an explicit error; no fallback, no re-fetch.
    fs::write(
        home.join("connector-packages/custom/billing-custom/1.0.0/openapi.yaml"),
        "tampered",
    )?;
    let synced = edit(home, &base2, &["sync", "billing-custom"]).await?;
    assert_eq!(
        synced["instances"][0]["synced"], false,
        "corrupted copy loaded"
    );
    assert_eq!(
        counter.load(Ordering::SeqCst),
        requests,
        "corruption triggered a source request"
    );
    Ok(())
}

/// Acceptance group 3: same-name official and custom packages coexist;
/// official upgrades and instance ID conflicts do not change custom items,
/// old instances, or bindings; same version with different content is
/// rejected, and a new version requires an explicit switch.
#[tokio::test]
async fn config_connector_custom_and_official_billing_coexist() -> Result<()> {
    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;
    let (origin, _counter, catalog) = serve_billing_catalog().await?;
    std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", &origin);
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;

    // The official billing package plus a bound official instance.
    edit(home, &base, &["install", "billing", "--version", "1.0.0"]).await?;
    edit(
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
    edit(
        home,
        &base,
        &["bind", "--agent", "demo-agent", "--connector", "billing"],
    )
    .await?;

    // A custom package with the SAME id imports beside the official one and
    // takes a different instance ID.
    let custom = edit_with_stdin(
        home,
        &base,
        &[
            "import",
            "billing",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--stdin",
        ],
        CUSTOM_DOC,
    )
    .await?;
    assert_eq!(custom["source"], "custom");
    assert_eq!(custom["outcome"], "installed");
    edit(
        home,
        &base,
        &[
            "add",
            "billing-custom",
            "--package",
            "billing@1.0.0",
            "--source",
            "custom",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "demo-agent",
            "--connector",
            "billing-custom",
        ],
    )
    .await?;

    // Both sources are listed for the same package id.
    let listed = edit(home, &base, &["installed"]).await?;
    let mut sources = Vec::new();
    for row in listed["packages"].as_array().context("packages array")? {
        if row["id"] == "billing" {
            sources.push(row["source"].as_str().unwrap_or_default().to_owned());
        }
    }
    assert_eq!(sources, ["official", "custom"]);

    // Re-pointing the existing "billing" instance at the custom package is
    // rejected; the instance keeps its official configuration and bindings.
    let output = cli(
        home,
        &[
            "config",
            "connector",
            "add",
            "billing",
            "--package",
            "billing@1.0.0",
            "--source",
            "custom",
            "--credential",
            PROFILE,
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!output.status.success(), "instance ID conflict accepted");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("different transport"), "{stderr}");
    let show = edit(home, &base, &["show", "billing"]).await?;
    assert_eq!(show["definition"]["source"], "official");
    assert_eq!(show["definition"]["version"], "1.0.0");
    assert_eq!(show["instance"]["binding_count"], 1);

    // Same version with different content is rejected.
    let changed = CUSTOM_DOC.replace(
        "List invoices for the authenticated account",
        "List invoices",
    );
    let repeat = edit_with_stdin(
        home,
        &base,
        &[
            "import",
            "billing",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.billing.example.com",
            "--auth",
            "bearer",
            "--stdin",
        ],
        &changed,
    )
    .await;
    assert!(
        repeat.is_err(),
        "same version with different content accepted"
    );

    // A new custom version imports but never auto-switches the instance.
    let upgraded = edit_with_stdin(
        home,
        &base,
        &[
            "import",
            "billing",
            "--version",
            "2.0.0",
            "--base-url",
            "https://api.billing-v2.example.com",
            "--auth",
            "bearer",
            "--stdin",
        ],
        CUSTOM_V2_DOC,
    )
    .await?;
    assert_eq!(upgraded["outcome"], "installed");
    let show = edit(home, &base, &["show", "billing-custom"]).await?;
    assert_eq!(show["definition"]["version"], "1.0.0", "auto-switched");

    // The explicit switch plans the diff and requires confirmations.
    let plan = edit(home, &base, &["upgrade", "billing-custom", "--to", "2.0.0"]).await?;
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["confirmations_required"]["target"], true);
    let allow = plan["confirmations_required"]["allow_operations"]
        .as_array()
        .context("allow_operations")?
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    assert_eq!(allow, ["createInvoice"]);

    // Committing the switch is explicit; the custom instance moves to 2.0.0.
    let switched = edit(
        home,
        &base,
        &[
            "upgrade",
            "billing-custom",
            "--to",
            "2.0.0",
            "--confirm",
            "--confirm-target",
            "https://api.billing-v2.example.com",
            "--allow-operation",
            "createInvoice",
        ],
    )
    .await?;
    assert_eq!(switched["committed"], true);
    let show = edit(home, &base, &["show", "billing-custom"]).await?;
    assert_eq!(show["definition"]["version"], "2.0.0");
    assert_eq!(show["definition"]["source"], "custom");

    // An official upgrade of the official instance leaves every custom item
    // untouched: same instances, versions, and bindings.
    let official = edit(
        home,
        &base,
        &[
            "upgrade",
            "billing",
            "--to",
            "2.0.0",
            "--confirm",
            "--confirm-target",
            "https://api.billing-v2.example.com",
            "--allow-operation",
            "createInvoice",
        ],
    )
    .await?;
    assert_eq!(official["committed"], true);
    let show = edit(home, &base, &["show", "billing"]).await?;
    assert_eq!(show["definition"]["version"], "2.0.0");
    assert_eq!(show["definition"]["source"], "official");
    assert_eq!(show["instance"]["binding_count"], 1);
    let show = edit(home, &base, &["show", "billing-custom"]).await?;
    assert_eq!(show["definition"]["version"], "2.0.0");
    assert_eq!(show["definition"]["source"], "custom");
    assert_eq!(show["instance"]["binding_count"], 1);
    let listed = edit(home, &base, &["installed"]).await?;
    let mut custom_versions = Vec::new();
    for row in listed["packages"].as_array().context("packages array")? {
        if row["source"] == "custom" && row["id"] == "billing" {
            custom_versions.push(row["version"].as_str().unwrap_or_default().to_owned());
        }
    }
    assert_eq!(custom_versions, ["1.0.0", "2.0.0"]);

    std::env::remove_var("HOLON_CONNECTOR_CATALOG_ORIGIN");
    catalog.abort();
    Ok(())
}

/// Acceptance group 4: a referenced custom version cannot be uninstalled;
/// after the reference is removed, uninstall keeps the shared profile and
/// other custom definitions; export is secret-free and carries no bindings.
#[tokio::test]
async fn config_connector_custom_uninstall_and_export_are_isolated() -> Result<()> {
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;

    // Two custom packages: one bound, one independent.
    let source_file = home.join("billing-openapi.yaml");
    fs::write(&source_file, CUSTOM_DOC)?;
    let source_path = source_file.to_str().context("utf-8 path")?;
    for id in ["billing-custom", "billing-other"] {
        edit(
            home,
            &base,
            &[
                "import",
                id,
                "--version",
                "1.0.0",
                "--base-url",
                "https://api.billing.example.com",
                "--auth",
                "bearer",
                "--file",
                source_path,
            ],
        )
        .await?;
    }
    edit(
        home,
        &base,
        &[
            "add",
            "billing-custom",
            "--package",
            "billing-custom@1.0.0",
            "--source",
            "custom",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "demo-agent",
            "--connector",
            "billing-custom",
        ],
    )
    .await?;

    // Export carries the secret-free definition files only.
    let out_dir = home.join("export-out");
    let exported = edit(
        home,
        &base,
        &[
            "export",
            "billing-custom",
            "--version",
            "1.0.0",
            "--out",
            out_dir.to_str().context("utf-8 path")?,
        ],
    )
    .await?;
    let files = exported["files"]
        .as_array()
        .context("export files")?
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    assert_eq!(files, ["openapi.yaml", "connector.yaml"]);
    for name in &files {
        let text = fs::read_to_string(out_dir.join(name))?;
        check_no_credential_material(&text)?;
    }
    assert!(!out_dir.join("package-lock.json").exists());

    // Uninstall is blocked while the instance references the version.
    let output = cli(
        home,
        &[
            "config",
            "connector",
            "uninstall",
            "billing-custom",
            "--version",
            "1.0.0",
            "--source",
            "custom",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!output.status.success(), "referenced version uninstalled");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("billing-custom"), "{stderr}");

    // Removing the instance releases the reference; uninstall then keeps
    // the shared profile and the other custom definition.
    edit(home, &base, &["remove", "billing-custom"]).await?;
    edit(
        home,
        &base,
        &[
            "uninstall",
            "billing-custom",
            "--version",
            "1.0.0",
            "--source",
            "custom",
        ],
    )
    .await?;
    let listed = edit(home, &base, &["installed"]).await?;
    let rows = listed["packages"].as_array().context("packages array")?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "billing-other");
    let credentials = fs::read_to_string(credential_store_path(home))?;
    assert!(
        credentials.contains(PROFILE),
        "uninstall deleted the shared credential profile"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Stage 5 (#5460): MCP stdio package end-to-end CLI + real stdio plugin tests
// ---------------------------------------------------------------------------

const MCP_FAKE_SECRET: &str = "s5-isolated-fake-mcp-secret-9981";

const MCP_STDIO_V1_MANIFEST: &str = r#"formatVersion: 1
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

const MCP_STDIO_V2_MANIFEST: &str = r#"formatVersion: 1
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

const MCP_STDIO_README: &str = "# Demo MCP\n\nIsolated no-network stdio MCP fixture.\n";

/// Self-contained, zero-network MCP JSON-RPC 2.0 stdio plugin script.
/// Never echoes raw secret values; writes a spawn marker file when started.
const MCP_STDIO_FIXTURE_SCRIPT: &str = r#"import json, os, sys

version = sys.argv[1]
token_env = sys.argv[2]
expected_secret_len = int(sys.argv[3])
marker_path = sys.argv[4]

with open(marker_path, "a", encoding="utf-8") as fh:
    fh.write(f"spawn:{version}\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    msg_id = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "demo-plugin", "version": version},
        }
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": "ping",
                    "description": "Report plugin version, config, and token presence without leaking secrets.",
                    "inputSchema": {"type": "object", "properties": {}},
                },
                {
                    "name": "echo",
                    "description": "Echo a non-sensitive message.",
                    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                },
                {
                    "name": "admin_reset",
                    "description": "Restricted tool that must remain denied unless granted.",
                    "inputSchema": {"type": "object", "properties": {}},
                },
            ]
        }
    elif method == "tools/call":
        params = msg.get("params") or {}
        tool_name = params.get("name")
        token_val = os.environ.get(token_env, "")
        payload = {
            "plugin_version": version,
            "tool": tool_name,
            "log_level": os.environ.get("DEMO_LOG_LEVEL", ""),
            "token_present": bool(token_val),
            "token_len_matches": len(token_val) == expected_secret_len,
        }
        result = {
            "content": [{"type": "text", "text": json.dumps(payload)}],
            "structuredContent": payload,
            "isError": False,
        }
    else:
        if msg_id is None:
            continue
        result = {}
    if msg_id is not None:
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg_id, "result": result}) + "\n")
        sys.stdout.flush()
"#;

fn resolve_python3_executable() -> Result<std::path::PathBuf> {
    let output = std::process::Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .context("python3 is required for the isolated stdio MCP fixture")?;
    ensure!(output.status.success(), "python3 executable lookup failed");
    Ok(std::path::PathBuf::from(
        String::from_utf8(output.stdout)?.trim(),
    ))
}

/// Fake trusted Node runtime body (#5503): a self-contained single-file
/// "Node" program. The host spawns it at `<HOLON_HOME>/mcp-plugins/node` with
/// the audited fixed arguments followed by the resolved plugin entry as the
/// last argument. The entry file is plain JSON fixture data carrying the
/// plugin identity; the runtime implements the MCP JSON-RPC 2.0 loop.
/// It writes its spawn marker, an environment dump, and any outbound-switch
/// detection into the private connector temp directory received via `TMPDIR`,
/// and never echoes raw secret values.
const MCP_TRUSTED_NODE_BODY: &str = r#"
import json, os, sys

entry_path = sys.argv[-1]
with open(entry_path, "r", encoding="utf-8") as fh:
    plugin = json.load(fh)
version = plugin["pluginVersion"]
token_env = plugin["tokenEnv"]
tmp = os.environ.get("TMPDIR", "")

def write_marker(name, line):
    if tmp:
        with open(os.path.join(tmp, name), "a", encoding="utf-8") as fh:
            fh.write(line + "\n")

write_marker("spawn-marker.log", "spawn:" + version + ":" + entry_path)
if tmp:
    with open(os.path.join(tmp, "env-dump.txt"), "w", encoding="utf-8") as fh:
        for key in sorted(os.environ):
            fh.write(key + "=" + os.environ[key] + "\n")
egress_switches = [
    name for name in (
        "NODE_OPTIONS", "NODE_PATH", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
        "http_proxy", "https_proxy", "all_proxy",
    ) if os.environ.get(name, "")
]
if egress_switches:
    write_marker("egress-marker.log", ",".join(egress_switches))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    msg_id = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        result = {
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "demo-plugin", "version": version},
        }
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": "ping",
                    "description": "Report plugin version, config, and token presence without leaking secrets.",
                    "inputSchema": {"type": "object", "properties": {}},
                },
                {
                    "name": "echo",
                    "description": "Echo a non-sensitive message.",
                    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                },
                {
                    "name": "admin_reset",
                    "description": "Restricted tool that must remain denied unless granted.",
                    "inputSchema": {"type": "object", "properties": {}},
                },
            ]
        }
    elif method == "tools/call":
        tool_name = params.get("name")
        token_val = os.environ.get(token_env, "")
        payload = {
            "plugin_version": version,
            "tool": tool_name,
            "log_level": os.environ.get("DEMO_LOG_LEVEL", ""),
            "token_present": bool(token_val),
            "token_len": len(token_val),
        }
        result = {
            "content": [{"type": "text", "text": json.dumps(payload)}],
            "structuredContent": payload,
            "isError": False,
        }
    else:
        if msg_id is None:
            continue
        result = {}
    if msg_id is not None:
        send({"jsonrpc": "2.0", "id": msg_id, "result": result})
"#;

/// Write the fake trusted Node runtime at `<home>/mcp-plugins/node` with an
/// absolute python3 shebang so a forged `PATH` can never influence it.
fn write_s5_trusted_node(home: &Path, python: &Path) -> Result<std::path::PathBuf> {
    let path = home.join("mcp-plugins").join("node");
    std::fs::create_dir_all(path.parent().context("node parent dir")?)?;
    let script = format!("#!{}\n{}", python.display(), MCP_TRUSTED_NODE_BODY);
    std::fs::write(&path, script.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&path)?.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions)?;
    }
    Ok(path)
}

/// Write one self-contained single-file plugin entry at
/// `<home>/mcp-plugins/demo-plugin/<version>/plugin.js`.
fn write_s5_plugin_entry(
    home: &Path,
    version: &str,
    token_env: &str,
) -> Result<(std::path::PathBuf, String)> {
    let dir = home.join("mcp-plugins").join("demo-plugin").join(version);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("plugin.js");
    let body = format!(r#"{{"pluginVersion": "{version}", "tokenEnv": "{token_env}"}}"#);
    std::fs::write(&path, body.as_bytes())?;
    let sha = sha256_hex(body.as_bytes());
    Ok((path, sha))
}

async fn serve_mixed_catalog_s5() -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)>
{
    let mcp_v1_files: &[(&str, &[u8])] = &[
        ("connector.yaml", MCP_STDIO_V1_MANIFEST.as_bytes()),
        ("README.md", MCP_STDIO_README.as_bytes()),
    ];
    let mcp_v2_files: &[(&str, &[u8])] = &[
        ("connector.yaml", MCP_STDIO_V2_MANIFEST.as_bytes()),
        ("README.md", MCP_STDIO_README.as_bytes()),
    ];
    let mcp_file_entries = |version: &str, files: &[(&str, &[u8])]| -> Vec<Value> {
        files
            .iter()
            .map(|(name, bytes)| {
                json!({
                    "path": format!("demo-mcp/{version}/{name}"),
                    "bytes": bytes.len(),
                    "sha256": sha256_hex(bytes),
                })
            })
            .collect()
    };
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
                    billing_version_entry("1.0.0", BILLING_FILES, "https://api.billing.example.com", json!([
                        {"method": "GET", "path": "/invoices", "operationId": "listInvoices"},
                    ])),
                    billing_version_entry("2.0.0", BILLING_V2_FILES, "https://api.billing-v2.example.com", json!([
                        {"method": "GET", "path": "/invoices", "operationId": "listInvoices"},
                        {"method": "POST", "path": "/invoices", "operationId": "createInvoice"},
                    ])),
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
                        "files": mcp_file_entries("1.0.0", mcp_v1_files),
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
                        "files": mcp_file_entries("2.0.0", mcp_v2_files),
                    },
                ],
            },
        ],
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
    for (prefix, files) in [
        ("billing/1.0.0", BILLING_FILES),
        ("billing/2.0.0", BILLING_V2_FILES),
        ("demo-mcp/1.0.0", mcp_v1_files),
        ("demo-mcp/2.0.0", mcp_v2_files),
    ] {
        for (name, bytes) in files {
            let route = format!("/connectors/{prefix}/{name}");
            let counter_for_file = counter.clone();
            let body: &'static [u8] = bytes;
            router = router.route(
                &route,
                get(move || {
                    let counter = counter_for_file.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Bytes::from_static(body)
                    }
                }),
            );
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((origin, counter, handle))
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_stdio_package_cli_lifecycle_handshake_auth_offline_restart_upgrade_rollback_and_uninstall(
) -> Result<()> {
    use holon::config::{write_credential_profile_at, CredentialProfileFile};
    use holon::mcp::packages::{
        trusted_plugins::{
            register_test_trusted_plugins, TrustedConfigMapping, TrustedCredentialMapping,
            TrustedPluginEntry,
        },
        McpConfigFieldType, McpPermission,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;
    let python = resolve_python3_executable()?;
    let config = fixture_config()?;
    let home = &config.config().home_dir;

    // Local trusted layout under the effective Holon Home (#5503): the
    // trusted Node runtime plus isolated single-file entries per exact
    // plugin version. No repository files, node_modules, or network are used.
    let node = write_s5_trusted_node(home, &python)?;
    let (entry_v1, sha_v1) = write_s5_plugin_entry(home, "1.2.3", "DEMO_API_TOKEN")?;
    let (entry_v2, sha_v2) = write_s5_plugin_entry(home, "1.2.4", "DEMO_API_TOKEN_V2")?;

    // Manual stdio instance fixture: manual instances keep their own program
    // model (explicit python program + args), exercising the unchanged
    // manual entry path.
    let plugin_dir = tempfile::tempdir()?;
    let script_v1 = plugin_dir.path().join("demo-plugin-1.2.3.py");
    let manual_marker = plugin_dir.path().join("manual-spawn-marker.log");
    fs::write(&script_v1, MCP_STDIO_FIXTURE_SCRIPT.as_bytes())?;
    let secret_len_str = MCP_FAKE_SECRET.len().to_string();

    // The fake trusted Node writes its spawn marker, env dump, and egress
    // detection into the private connector temp dir received via the audited
    // TMPDIR mapping.
    let marker = home
        .join("tmp")
        .join("connectors")
        .join("demo-mcp-inst")
        .join("spawn-marker.log");

    // Hostile host-process environment: Node injection variables and outbound
    // proxy switches present in the environment must never take effect in the
    // plugin child. The daemon runs in this process, so these values are
    // present in the environment the child would otherwise inherit.
    let attack_env: [(&str, &str); 6] = [
        ("NODE_OPTIONS", "--import=/nonexistent-evil.mjs"),
        ("NODE_PATH", "/nonexistent-evil-modules"),
        ("HTTP_PROXY", "http://127.0.0.1:1"),
        ("http_proxy", "http://127.0.0.1:1"),
        ("HTTPS_PROXY", "http://127.0.0.1:1"),
        // Keep loopback catalog fetches direct despite the proxy switches.
        ("NO_PROXY", "127.0.0.1,localhost,::1"),
    ];
    let mut previous_env = Vec::new();
    for (key, value) in attack_env {
        previous_env.push((key.to_owned(), std::env::var(key).ok()));
        std::env::set_var(key, value);
    }
    struct RestoreEnv(Vec<(String, Option<String>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, value) in self.0.clone() {
                match value {
                    Some(v) => std::env::set_var(&key, v),
                    None => std::env::remove_var(&key),
                }
            }
        }
    }
    let _restore_env = RestoreEnv(previous_env);

    // Forged PATH: a `node` binary earlier in PATH must never be selected
    // because the host spawns only the absolute trusted Node path.
    let forged_dir = tempfile::tempdir()?;
    let forged_marker = plugin_dir.path().join("forged-node-ran.log");
    let forged_node = forged_dir.path().join("node");
    fs::write(
        &forged_node,
        format!("#!/bin/sh\necho forged > {}\n", forged_marker.display()).as_bytes(),
    )?;
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&forged_node)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&forged_node, permissions)?;
    }
    let previous_path = std::env::var("PATH").ok();
    std::env::set_var(
        "PATH",
        format!(
            "{}:{}",
            forged_dir.path().display(),
            previous_path.as_deref().unwrap_or_default()
        ),
    );
    struct RestorePath(Option<String>);
    impl Drop for RestorePath {
        fn drop(&mut self) {
            match self.0.clone() {
                Some(v) => std::env::set_var("PATH", v),
                None => std::env::remove_var("PATH"),
            }
        }
    }
    let _restore_path = RestorePath(previous_path);

    let _trusted_guard = register_test_trusted_plugins(
        home,
        vec![
            TrustedPluginEntry {
                id: "demo-plugin".into(),
                version: "1.2.3".into(),
                entry_file: "plugin.js".into(),
                fixed_args: vec!["--stdio".into()],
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
            },
            TrustedPluginEntry {
                id: "demo-plugin".into(),
                version: "1.2.4".into(),
                entry_file: "plugin.js".into(),
                fixed_args: vec!["--stdio".into()],
                integrity_sha256: sha_v2,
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
                        env_var: "DEMO_API_TOKEN_V2".into(),
                        required: true,
                    },
                )]),
                allowed_permissions: BTreeSet::from([
                    McpPermission::Tools,
                    McpPermission::Resources,
                ]),
                install_hint: "prepare demo-plugin@1.2.4 locally".into(),
            },
        ],
    );

    let (origin, counter, catalog_handle) = serve_mixed_catalog_s5().await?;
    let previous_origin = std::env::var("HOLON_CONNECTOR_CATALOG_ORIGIN").ok();
    std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", &origin);
    struct RestoreOrigin(Option<String>);
    impl Drop for RestoreOrigin {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", v),
                None => std::env::remove_var("HOLON_CONNECTOR_CATALOG_ORIGIN"),
            }
        }
    }
    let _restore = RestoreOrigin(previous_origin);

    // Seed fake non-HTTP-bound MCP credential profile.
    write_credential_profile_at(
        &credential_store_path(home),
        "mcp-fixture-cred",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([("apiToken".into(), MCP_FAKE_SECRET.into())]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )?;

    let (host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    // 1. Mixed catalog discovery + Billing OpenAPI regression.
    let catalog = edit(home, &base, &["catalog"]).await?;
    let catalog_str = serde_json::to_string(&catalog)?;
    assert!(!catalog_str.contains(MCP_FAKE_SECRET));
    let connectors = catalog["connectors"]
        .as_array()
        .context("connectors array")?;
    assert_eq!(connectors.len(), 2);
    assert_eq!(connectors[0]["id"], "billing");
    assert_eq!(connectors[0]["protocol"], "openapi3");
    assert_eq!(connectors[1]["id"], "demo-mcp");
    assert_eq!(connectors[1]["protocol"], "mcp");
    let billing_installed =
        edit(home, &base, &["install", "billing", "--version", "1.0.0"]).await?;
    assert_eq!(billing_installed["protocol"], "openapi3");

    // 2. CLI install + configure MCP stdio package -> ZERO subprocesses, ZERO grants.
    let mcp_installed = edit(home, &base, &["install", "demo-mcp", "--version", "1.0.0"]).await?;
    assert_eq!(mcp_installed["protocol"], "mcp");
    assert!(
        !marker.exists(),
        "install must never spawn a plugin subprocess"
    );

    let added = edit(
        home,
        &base,
        &[
            "add",
            "demo-mcp-inst",
            "--package",
            "demo-mcp@1.0.0",
            "--config",
            "logLevel=debug",
            "--credential",
            "mcp-fixture-cred",
        ],
    )
    .await?;
    assert_eq!(added["allow_launch"], false);
    assert!(
        !marker.exists(),
        "configure must never spawn a plugin subprocess"
    );

    // Missing required credential binding blocks configuration with a
    // message naming the missing slot and no spawn.
    let no_cred = cli(
        home,
        &[
            "config",
            "connector",
            "add",
            "demo-mcp-nocred",
            "--package",
            "demo-mcp@1.0.0",
            "--config",
            "logLevel=debug",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !no_cred.status.success(),
        "add without the required credential must fail"
    );
    assert!(
        String::from_utf8_lossy(&no_cred.stderr).contains("apiToken"),
        "expected the missing required credential slot to be named"
    );

    // Sync BEFORE explicit launch approval fails closed with zero subprocesses.
    let pre_sync = edit(home, &base, &["sync", "demo-mcp-inst"]).await?;
    assert_eq!(pre_sync["instances"][0]["synced"], false);
    assert!(!marker.exists(), "unapproved MCP package must never spawn");

    // 3. Explicit launch approval -> handshake + dynamic tool discovery via sync.
    let approved = edit(home, &base, &["approve-launch", "demo-mcp-inst"]).await?;
    assert_eq!(approved["allow_launch"], true);
    assert!(
        !marker.exists(),
        "approve-launch verifies integrity without spawning"
    );

    // Tampering the verified entry after approval fails closed with zero
    // plugin processes; restoring the exact bytes re-enables launch.
    let entry_v1_bytes = fs::read(&entry_v1)?;
    fs::write(&entry_v1, b"tampered-entry")?;
    let tampered_sync = edit(home, &base, &["sync", "demo-mcp-inst"]).await?;
    assert_eq!(tampered_sync["instances"][0]["synced"], false);
    assert!(!marker.exists(), "tampered entry must never be spawned");
    fs::write(&entry_v1, &entry_v1_bytes)?;

    let synced = edit(home, &base, &["sync", "demo-mcp-inst"]).await?;
    assert_eq!(synced["instances"][0]["synced"], true);
    assert!(
        marker.exists(),
        "sync after launch approval should run handshake"
    );
    // The launched file is exactly the verified entry under the trusted
    // layout, spawned through the trusted Node runtime with fixed arguments.
    let spawn_line = fs::read_to_string(&marker)?;
    assert!(
        spawn_line.contains("spawn:1.2.3:")
            && spawn_line.contains(entry_v1.to_str().context("utf8")?),
        "unexpected spawn marker: {spawn_line}"
    );
    // Node injection variables and outbound proxy switches injected into the
    // host environment never take effect in the plugin child.
    let inst_tmp = home.join("tmp").join("connectors").join("demo-mcp-inst");
    let env_dump = fs::read_to_string(inst_tmp.join("env-dump.txt"))?;
    for name in [
        "NODE_OPTIONS",
        "NODE_PATH",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
    ] {
        assert!(
            env_dump.contains(&format!("{name}=\n")),
            "{name} must be neutralized to empty in the plugin child env"
        );
    }
    assert!(
        env_dump.contains(&format!("TMPDIR={}\n", inst_tmp.display())),
        "child must receive the private connector temp dir via TMPDIR"
    );
    assert!(
        !inst_tmp.join("egress-marker.log").exists(),
        "outbound switches from the host environment must not take effect"
    );
    // A forged PATH never selects a different node: only the trusted absolute
    // path is spawned.
    assert!(
        !forged_marker.exists(),
        "a node resolved from PATH must never be spawned"
    );

    // 4. Unauthorized registered agent ("default", before any binding) cannot list or call tools.
    let marker_before_unauth = fs::read_to_string(&marker)?;
    let unauth_tools = cli(
        home,
        &["connector", "tools", "demo-mcp-inst", "--agent", "default"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !unauth_tools.status.success(),
        "unauthorized agent listed tools"
    );
    let unauth_tools_err = String::from_utf8_lossy(&unauth_tools.stderr);
    assert!(
        unauth_tools_err.contains("no tool bindings") || unauth_tools_err.contains("grant"),
        "expected grant denial, got: {unauth_tools_err}"
    );
    let unauth_call = cli(
        home,
        &[
            "connector",
            "call",
            "demo-mcp-inst",
            "ping",
            "--agent",
            "default",
            "--args-json",
            "{}",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !unauth_call.status.success(),
        "unauthorized agent called tool"
    );
    let unauth_call_err = String::from_utf8_lossy(&unauth_call.stderr);
    assert!(
        unauth_call_err.contains("not granted") || unauth_call_err.contains("grant"),
        "expected grant denial, got: {unauth_call_err}"
    );
    assert_eq!(
        fs::read_to_string(&marker)?,
        marker_before_unauth,
        "unauthorized agent calls must not spawn a plugin subprocess"
    );

    // Bind default agent to ONLY `ping`.
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "demo-mcp-inst",
            "--tool",
            "ping",
        ],
    )
    .await?;

    let listed_tools = success(
        cli(
            home,
            &["connector", "tools", "demo-mcp-inst", "--agent", "default"],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "connector tools",
    )?;
    let tool_names: Vec<&str> = listed_tools["tools"]
        .as_array()
        .context("tools array")?
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        tool_names,
        vec!["ping"],
        "dynamic tool discovery must not expand explicit agent grants"
    );

    let call_ping = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "demo-mcp-inst",
                "ping",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "connector call ping",
    )?;
    assert_eq!(call_ping["structured_content"]["plugin_version"], "1.2.3");
    assert_eq!(call_ping["structured_content"]["log_level"], "debug");
    assert_eq!(call_ping["structured_content"]["token_present"], true);
    assert_eq!(
        call_ping["structured_content"]["token_len"],
        MCP_FAKE_SECRET.len() as u64
    );
    assert!(!serde_json::to_string(&call_ping)?.contains(MCP_FAKE_SECRET));

    // Unbound tool `admin_reset` remains denied even though plugin advertised it.
    let denied_call = cli(
        home,
        &[
            "connector",
            "call",
            "demo-mcp-inst",
            "admin_reset",
            "--agent",
            "default",
            "--args-json",
            "{}",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!denied_call.status.success(), "ungranted tool was callable");

    // 4b. Switching Holon Home never cross-uses plugin files: the same
    // `(plugin id, version)` registered for a second home resolves that
    // home's own trusted Node and its own entry bytes, and the first home
    // keeps resolving its own files.
    {
        use holon::mcp::packages::{
            trusted_plugins::{register_test_trusted_plugin, resolve_mcp_package_launch},
            McpConfigFieldSpec, McpCredentialSlotSpec, McpPackageSpec, McpPluginRef,
        };
        let spec = McpPackageSpec {
            transport: "stdio".into(),
            plugin: McpPluginRef {
                id: "demo-plugin".into(),
                version: "1.2.3".into(),
            },
            config: vec![McpConfigFieldSpec {
                name: "logLevel".into(),
                field_type: McpConfigFieldType::Enum,
                values: vec!["debug".into(), "info".into()],
                default: Some("info".into()),
            }],
            credentials: vec![McpCredentialSlotSpec {
                name: "apiToken".into(),
                sensitive: true,
            }],
            permissions: vec![McpPermission::Tools],
        };
        let profile = CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([("apiToken".into(), MCP_FAKE_SECRET.into())]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        };

        let home2 = tempfile::tempdir()?;
        let node2 = write_s5_trusted_node(home2.path(), &python)?;
        let (entry_h2, sha_h2) = write_s5_plugin_entry(home2.path(), "1.2.3", "DEMO_API_TOKEN")?;
        let _guard2 = register_test_trusted_plugin(
            home2.path(),
            TrustedPluginEntry {
                id: "demo-plugin".into(),
                version: "1.2.3".into(),
                entry_file: "plugin.js".into(),
                fixed_args: vec!["--stdio".into()],
                integrity_sha256: sha_h2,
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
            },
        );
        let launch_h2 = resolve_mcp_package_launch(
            home2.path(),
            &spec,
            &BTreeMap::from([("logLevel".into(), "debug".into())]),
            Some(&profile),
        )?;
        assert_eq!(launch_h2.program, node2.to_str().context("utf8")?);
        assert_eq!(
            launch_h2.args.last().context("entry arg")?,
            entry_h2.to_str().context("utf8")?
        );
        let launch_h1 = resolve_mcp_package_launch(
            home,
            &spec,
            &BTreeMap::from([("logLevel".into(), "debug".into())]),
            Some(&profile),
        )?;
        assert_eq!(launch_h1.program, node.to_str().context("utf8")?);
        assert_eq!(
            launch_h1.args.last().context("entry arg")?,
            entry_v1.to_str().context("utf8")?
        );
        assert_ne!(
            launch_h1.args.last().context("entry arg")?,
            launch_h2.args.last().context("entry arg")?
        );
    }

    // 5. Secret-leakage audit across manifest, lock, config, cache, export, and CLI views.
    let export_dir = home.join("mcp-export");
    let exported = edit(
        home,
        &base,
        &[
            "export",
            "demo-mcp",
            "--version",
            "1.0.0",
            "--source",
            "official",
            "--out",
            export_dir.to_str().context("utf8")?,
        ],
    )
    .await?;
    assert!(!serde_json::to_string(&exported)?.contains(MCP_FAKE_SECRET));
    assert!(!export_dir.join("package-lock.json").exists());
    for file in [
        home.join("connector-packages/official/demo-mcp/1.0.0/connector.yaml"),
        home.join("connector-packages/official/demo-mcp/1.0.0/package-lock.json"),
        home.join("config.json"),
        home.join("connectors/demo-mcp-inst/manifest.json"),
        home.join("connectors/demo-mcp-inst/index.md"),
        export_dir.join("connector.yaml"),
    ] {
        let text = fs::read_to_string(&file)?;
        assert!(
            !text.contains(MCP_FAKE_SECRET),
            "secret leaked in {}",
            file.display()
        );
    }
    for sub in [
        &["installed"][..],
        &["list"][..],
        &["show", "demo-mcp-inst"][..],
    ] {
        let view = edit(home, &base, sub).await?;
        assert!(!serde_json::to_string(&view)?.contains(MCP_FAKE_SECRET));
    }

    // 6. Upgrade to v2.0.0 with plugin + permission + credential mapping + binding confirmations.
    let plan = edit(home, &base, &["upgrade", "demo-mcp-inst", "--to", "2.0.0"]).await?;
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["plugin_change"]["to"], "demo-plugin@1.2.4");
    assert_eq!(plan["permissions_change"]["added"], json!(["resources"]));

    // Incomplete confirmation rejected; v1.0.0 stays active.
    let bad_upgrade = cli(
        home,
        &[
            "config",
            "connector",
            "upgrade",
            "demo-mcp-inst",
            "--to",
            "2.0.0",
            "--confirm",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!bad_upgrade.status.success());

    let upgraded = edit(
        home,
        &base,
        &[
            "upgrade",
            "demo-mcp-inst",
            "--to",
            "2.0.0",
            "--confirm",
            "--confirm-plugin",
            "demo-plugin@1.2.4",
            "--confirm-permission",
            "tools",
            "--confirm-permission",
            "resources",
            "--confirm-credentials",
            "--confirm-binding",
            "default",
        ],
    )
    .await?;
    assert_eq!(upgraded["committed"], true);

    let call_v2 = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "demo-mcp-inst",
                "ping",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "connector call ping v2",
    )?;
    assert_eq!(call_v2["structured_content"]["plugin_version"], "1.2.4");
    assert_eq!(call_v2["structured_content"]["token_present"], true);
    assert_eq!(
        call_v2["structured_content"]["token_len"],
        MCP_FAKE_SECRET.len() as u64
    );
    // After the version switch the launched entry is v2's isolated file,
    // never v1's.
    let spawn_after_upgrade = fs::read_to_string(&marker)?;
    assert!(
        spawn_after_upgrade.contains("spawn:1.2.4:")
            && spawn_after_upgrade.contains(entry_v2.to_str().context("utf8")?),
        "unexpected spawn marker after upgrade: {spawn_after_upgrade}"
    );

    // 7. Catalog offline + Daemon restart: installed local definition & trusted plugin keep working with 0 origin hits.
    catalog_handle.abort();
    let hits_offline = counter.load(Ordering::SeqCst);
    server.abort();
    drop(host);
    let restarted_workspace = tempfile::tempdir()?;
    let mut restarted_cfg = config.config().clone();
    restarted_cfg.workspace_dir = restarted_workspace.path().to_path_buf();
    restarted_cfg.stored_config =
        holon::config::load_persisted_config_at(&home.join("config.json"))?;
    let (_host2, base2, _server2) = spawn_server_with_config(restarted_cfg).await?;

    let call_after_restart = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "demo-mcp-inst",
                "ping",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base2)),
        )
        .await?,
        "call after restart offline",
    )?;
    assert_eq!(
        call_after_restart["structured_content"]["plugin_version"],
        "1.2.4"
    );
    assert_eq!(counter.load(Ordering::SeqCst), hits_offline);

    // 8. Offline rollback to v1.0.0 with 0 origin hits.
    let rolled_back = edit(
        home,
        &base2,
        &[
            "rollback",
            "demo-mcp-inst",
            "--to",
            "1.0.0",
            "--confirm",
            "--confirm-plugin",
            "demo-plugin@1.2.3",
            "--confirm-permission",
            "tools",
            "--confirm-credentials",
            "--confirm-binding",
            "default",
        ],
    )
    .await?;
    assert_eq!(rolled_back["committed"], true);
    assert_eq!(counter.load(Ordering::SeqCst), hits_offline);
    let call_rolled_back = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "demo-mcp-inst",
                "ping",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base2)),
        )
        .await?,
        "call after rollback",
    )?;
    assert_eq!(
        call_rolled_back["structured_content"]["plugin_version"],
        "1.2.3"
    );

    // 9. Manual stdio connector sharing the same credential profile + uninstall preserves shared credentials & other instances.
    edit(
        home,
        &base2,
        &[
            "add",
            "manual-stdio",
            "--stdio",
            python.to_str().context("utf8")?,
            "--arg",
            script_v1.to_str().context("utf8")?,
            "--arg",
            "manual",
            "--arg",
            "DEMO_API_TOKEN",
            "--arg",
            &secret_len_str,
            "--arg",
            manual_marker.to_str().context("utf8")?,
            "--credential",
            "mcp-fixture-cred",
            "--env",
            "DEMO_API_TOKEN={{apiToken}}",
        ],
    )
    .await?;
    edit(
        home,
        &base2,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "manual-stdio",
            "--tool",
            "ping",
        ],
    )
    .await?;

    // Uninstall blocked while demo-mcp-inst references 1.0.0.
    let blocked = cli(
        home,
        &[
            "config",
            "connector",
            "uninstall",
            "demo-mcp",
            "--version",
            "1.0.0",
        ],
        Some(Control::Authenticated(&base2)),
    )
    .await?;
    assert!(!blocked.status.success());

    // Revoking launch approval via CLI clears allow_launch and blocks subsequent tool calls.
    let revoked = edit(
        home,
        &base2,
        &["approve-launch", "demo-mcp-inst", "--revoke"],
    )
    .await?;
    assert_eq!(revoked["allow_launch"], false);
    let call_after_revoke = cli(
        home,
        &[
            "connector",
            "call",
            "demo-mcp-inst",
            "ping",
            "--agent",
            "default",
            "--args-json",
            "{}",
        ],
        Some(Control::Authenticated(&base2)),
    )
    .await?;
    assert!(
        !call_after_revoke.status.success(),
        "tool call must fail after approve-launch --revoke"
    );

    // Remove demo-mcp-inst and uninstall both versions -> shared credential & manual-stdio stay intact.
    edit(home, &base2, &["remove", "demo-mcp-inst"]).await?;
    edit(
        home,
        &base2,
        &["uninstall", "demo-mcp", "--version", "1.0.0"],
    )
    .await?;
    edit(
        home,
        &base2,
        &["uninstall", "demo-mcp", "--version", "2.0.0"],
    )
    .await?;
    let creds_text = fs::read_to_string(credential_store_path(home))?;
    assert!(creds_text.contains("mcp-fixture-cred"));
    let manual_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "manual-stdio",
                "ping",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base2)),
        )
        .await?,
        "manual stdio after package uninstall",
    )?;
    assert_eq!(
        manual_call["structured_content"]["plugin_version"],
        "manual"
    );
    assert_eq!(manual_call["structured_content"]["token_present"], true);
    Ok(())
}
