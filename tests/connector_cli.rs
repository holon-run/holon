mod support;

use anyhow::{ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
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
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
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

async fn edit_failed_json(home: &Path, base: &str, args: &[&str]) -> Result<(Value, String)> {
    let command = ["config", "connector"]
        .into_iter()
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    let output = cli(home, &command, Some(Control::Authenticated(base))).await?;
    ensure!(
        !output.status.success(),
        "{} unexpectedly succeeded",
        args[0]
    );
    let stdout = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("{}: expected JSON stdout on failure", args[0]))?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((stdout, stderr))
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
            "bindings": [{
                "agent_id": "demo-agent",
                "tools": ["*"],
                "events": [],
                "source": "canonical",
                "access_scope": "direct",
            }],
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
    let (failed_sync, failed_stderr) =
        edit_failed_json(home, &base, &["sync", connector_id]).await?;
    assert_eq!(failed_sync["instances"][0]["connector_id"], connector_id);
    assert_eq!(failed_sync["instances"][0]["synced"], false);
    assert!(
        failed_sync["instances"][0]["error"]["code"]
            .as_str()
            .is_some_and(|code| !code.is_empty()),
        "failed sync must include error code: {failed_sync}"
    );
    assert!(
        failed_sync["instances"][0]["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "failed sync must include error message: {failed_sync}"
    );
    assert!(failed_stderr.contains(connector_id), "{failed_stderr}");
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
    assert_eq!(for_agent("writer")["source"], json!("canonical"));
    assert_eq!(for_agent("writer")["access_scope"], json!("direct"));
    assert_eq!(for_agent("events")["tools"], json!(["*"]));
    assert_eq!(for_agent("events")["source"], json!("canonical"));
    assert_eq!(for_agent("events")["access_scope"], json!("direct"));
    assert!(shown.get("grants").is_none());
    let persisted: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let connectors = &persisted["connectors"];
    assert_eq!(
        connectors["instances"]["demo"]["transport"],
        "streamable_http"
    );
    assert_eq!(connectors["access"].as_array().unwrap().len(), 3);
    assert_eq!(connectors["bindings"].as_array().unwrap().len(), 1);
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

    // Adding and revoking wildcard access invalidates all affected agent indexes, leaving other connectors intact.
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

    // Partial --tool/--event unbind is rejected without changing config or invalidating indexes.
    fs::write(&reader, "rebuilt catalog")?;
    let partial_args = [unbind("reader").as_slice(), &["--tool", "list"]].concat();
    let before_partial = fs::read(&path)?;
    assert!(edit(home, &base, &partial_args).await.is_err());
    assert_eq!(fs::read(&path)?, before_partial);
    assert!(reader.exists());

    edit(home, &base, &unbind("events")).await?;
    fs::write(&writer, "rebuilt catalog")?;
    edit(home, &base, &unbind("writer")).await?;
    assert!(!writer.exists());
    assert!(reader.exists());
    assert!(other.exists());
    let remaining = edit(home, &base, &["show", "demo"]).await?;
    assert_eq!(remaining["bindings"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["bindings"][0]["agent_id"], "reader");

    // Wildcard coverage prevents unbinding a direct agent and must not invalidate its index.
    edit(home, &base, &bind("*")).await?;
    fs::write(&reader, "rebuilt catalog")?;
    let before = fs::read(&path)?;
    assert!(edit(home, &base, &unbind("reader")).await.is_err());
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
    // Under connector-wide access, granting access to the connector allows all
    // operations declared by the connector for the authorized agent.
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

/// Reads one complete HTTP/1.1 request from `stream` before returning, so a
/// mock that closes the connection immediately after this point always closes
/// *after* the client has written the full request body.
///
/// Buffers until the header terminator (`\r\n\r\n`), parses `Content-Length`,
/// then reads the remaining body bytes. Without this, a single `read` can race
/// the client's write and close the socket mid-request, turning a post-send EOF
/// contract into a pre-send `control_request_not_sent` failure.
async fn read_full_http_request<S>(stream: &mut S) -> std::io::Result<Vec<u8>>
where
    S: AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(buf);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_terminator(&buf) {
            break pos;
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = header_text
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn find_header_terminator(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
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

#[tokio::test]
async fn package_cli_registers_shared_header_values_and_calls_only_after_grant() -> Result<()> {
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let router = Router::new().route(
        "/read",
        get(move |headers: HeaderMap| async move {
            sent.send(headers).unwrap();
            Json(json!({"ok":true}))
        }),
    );
    let mock = tokio::spawn(async move { axum::serve(listener, router).await });
    let dir = home.join("connector-packages/official/demo/1.0.0");
    std::fs::create_dir_all(&dir)?;
    let auth = json!({"type":"headers",
        "fields":[{"name":"apiToken","sensitive":true},{"name":"appKey","sensitive":true}],
        "headers":[{"name":"Authorization","template":"Bearer {{apiToken}}"},{"name":"X-App-Key","template":"{{appKey}}"}]});
    let manifest = json!({"formatVersion":1,"id":"demo","version":"1.0.0",
        "protocol":"openapi3","baseUrl":endpoint,"apiSchema":"openapi.json","auth":auth});
    let schema = json!({"openapi":"3.0.3","info":{"title":"Fixture","version":"1"},
        "servers":[{"url":endpoint}],
        "paths":{"/read":{"get":{"responses":{"200":{"description":"OK"}}}}}});
    let mut files = vec![];
    for (name, data) in [("connector.yaml", manifest), ("openapi.json", schema)] {
        let bytes = serde_json::to_vec(&data)?;
        std::fs::write(dir.join(name), &bytes)?;
        files.push(json!({"path":format!("demo/1.0.0/{name}"),"bytes":bytes.len(),"sha256":sha256_hex(&bytes)}));
    }
    let lock = json!({"schema":1,"source":"official","origin":endpoint,"id":"demo","version":"1.0.0",
        "name":"Demo","summary":"Fixture","protocol":"openapi3","base_url":endpoint,
        "auth_type":"headers","auth":auth,"capabilities":["http","openapi3"],"files":files,
        "installed_at":"2026-01-01T00:00:00Z"});
    std::fs::write(dir.join("package-lock.json"), serde_json::to_vec(&lock)?)?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_holon"))
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .current_dir(home)
        .kill_on_drop(true)
        .args([
            "config",
            "credentials",
            "--offline",
            "set",
            "shared",
            "--kind",
            "api_key",
            "--package",
            "demo@1.0.0",
            "--fields-json-stdin",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"fields":{"apiToken":"sample-private-token","appKey":"sample-private-key"}}"#,
        )
        .await?;
    let output = timeout(Duration::from_secs(10), child.wait_with_output()).await??;
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(!diagnostics.contains("sample-private"));
    assert!(diagnostics.contains(&endpoint) && diagnostics.contains("X-App-Key"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("sample-private"));
    success(output, "save package credential")?;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let listed = edit(home, &base, &["installed"]).await?;
    assert_eq!(
        listed["packages"][0]["http_auth"]["headers"],
        auth["headers"]
    );
    assert!(!listed.to_string().contains("sample-private"));
    edit(
        home,
        &base,
        &[
            "add",
            "fixture",
            "--package",
            "demo@1.0.0",
            "--credential",
            "shared",
        ],
    )
    .await?;
    sync(home, &base).await?;
    assert!(!call(home, &base, "get:/read", "{}").await?.status.success());
    assert!(received.try_recv().is_err());
    grant(home, &base, "get:/read").await?;
    assert_eq!(
        call_data(call(home, &base, "get:/read", "{}").await?)?,
        json!({"ok":true})
    );
    let sent = received.try_recv()?;
    assert_eq!(sent["authorization"], "Bearer sample-private-token");
    assert_eq!(sent["x-app-key"], "sample-private-key");
    mock.abort();
    Ok(())
}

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
    let (synced, synced_stderr) =
        edit_failed_json(home, &base2, &["sync", "billing-custom"]).await?;
    assert_eq!(
        synced["instances"][0]["synced"], false,
        "corrupted copy loaded"
    );
    assert_eq!(
        synced["instances"][0]["error"]["code"],
        "source_unavailable"
    );
    assert!(synced_stderr.contains("billing-custom"), "{synced_stderr}");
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
    assert_eq!(plan["confirmations_required"]["target"], false);
    assert_eq!(
        plan["to_http"]["target"],
        "https://api.billing-v2.example.com"
    );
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
// Stage 5 (#5460 / #5509): MCP stdio package end-to-end CLI + shared stdio tests
// ---------------------------------------------------------------------------

const MCP_FAKE_SECRET: &str = "s5-isolated-fake-mcp-secret-9981";
const MCP_UNRELATED_SECRET: &str = "s5-unrelated-secret-must-not-inject-7742";
const MCP_SPECIAL_ARG_1: &str = "--label=hello world; a&b: c";
const MCP_SPECIAL_ARG_2: &str = "two words $RAW";

fn render_mcp_stdio_v1_manifest(command: &str, args: &[String]) -> String {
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

fn render_mcp_stdio_v2_manifest(command: &str, args: &[String]) -> String {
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

const MCP_STDIO_README: &str = "# Demo MCP\n\nIsolated no-network stdio MCP fixture.\n";

/// Self-contained, zero-network MCP JSON-RPC 2.0 stdio server script.
/// Never echoes raw secret values; reports exact argv and declared env facts;
/// writes a spawn marker file when started.
const MCP_STDIO_FIXTURE_SCRIPT: &str = r#"import json, os, sys

version = sys.argv[1]
token_env = sys.argv[2]
expected_secret_len = int(sys.argv[3])
marker_path = sys.argv[4]
extra_args = sys.argv[5:]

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
            "serverInfo": {"name": "demo-mcp-server", "version": version},
        }
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": "ping",
                    "description": "Report server version, argv, config, and token presence without leaking secrets.",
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
        unrelated_present = any(
            "unrelated-secret-must-not-inject" in val for val in os.environ.values()
        )
        payload = {
            "server_version": version,
            "tool": tool_name,
            "extra_args": extra_args,
            "workspace": os.environ.get("DEMO_WORKSPACE", ""),
            "log_level": os.environ.get("DEMO_LOG_LEVEL", ""),
            "optional_tag_present": "DEMO_OPTIONAL_TAG" in os.environ,
            "token_present": bool(token_val),
            "token_len_matches": len(token_val) == expected_secret_len,
            "unrelated_secret_present": unrelated_present,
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

async fn serve_mixed_catalog_s5(
    command: &str,
    args_v1: &[String],
    args_v2: &[String],
) -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)> {
    let v1_manifest = render_mcp_stdio_v1_manifest(command, args_v1).into_bytes();
    let v2_manifest = render_mcp_stdio_v2_manifest(command, args_v2).into_bytes();
    let readme = MCP_STDIO_README.as_bytes().to_vec();
    let mcp_v1_files: Vec<(&str, Vec<u8>)> = vec![
        ("connector.yaml", v1_manifest.clone()),
        ("README.md", readme.clone()),
    ];
    let mcp_v2_files: Vec<(&str, Vec<u8>)> = vec![
        ("connector.yaml", v2_manifest.clone()),
        ("README.md", readme.clone()),
    ];
    let mcp_file_entries = |version: &str, files: &[(&str, Vec<u8>)]| -> Vec<Value> {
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
                "summary": "Isolated stdio MCP fixture.",
                "protocol": "mcp",
                "versions": [
                    {
                        "version": "1.0.0",
                        "transport": "stdio",
                        "command": command,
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
                        "files": mcp_file_entries("1.0.0", &mcp_v1_files),
                    },
                    {
                        "version": "2.0.0",
                        "transport": "stdio",
                        "command": command,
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
                        "files": mcp_file_entries("2.0.0", &mcp_v2_files),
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
    for (prefix, files) in [
        ("demo-mcp/1.0.0", mcp_v1_files),
        ("demo-mcp/2.0.0", mcp_v2_files),
    ] {
        for (name, bytes) in files {
            let route = format!("/connectors/{prefix}/{name}");
            let counter_for_file = counter.clone();
            let body = Bytes::from(bytes);
            router = router.route(
                &route,
                get(move || {
                    let counter = counter_for_file.clone();
                    let body = body.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        body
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

#[tokio::test]
async fn mcp_stdio_package_cli_lifecycle_shared_stdio_parity_offline_restart_upgrade_rollback_and_uninstall(
) -> Result<()> {
    use holon::config::{write_credential_profile_at, CredentialProfileFile};
    use std::collections::BTreeMap;

    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;
    let python = resolve_python3_executable()?;
    let python_str = python.to_str().context("utf8")?.to_owned();
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let fixture_dir = tempfile::tempdir()?;
    let script_v1 = fixture_dir.path().join("demo-mcp-1.2.3.py");
    let script_v2 = fixture_dir.path().join("demo-mcp-1.2.4.py");
    let marker = fixture_dir.path().join("spawn-marker.log");
    fs::write(&script_v1, MCP_STDIO_FIXTURE_SCRIPT.as_bytes())?;
    fs::write(
        &script_v2,
        format!("{MCP_STDIO_FIXTURE_SCRIPT}# v2\n").as_bytes(),
    )?;
    let secret_len_str = MCP_FAKE_SECRET.len().to_string();

    let args_v1 = vec![
        script_v1.to_str().context("utf8")?.to_owned(),
        "1.2.3".to_owned(),
        "DEMO_API_TOKEN".to_owned(),
        secret_len_str.clone(),
        marker.to_str().context("utf8")?.to_owned(),
        MCP_SPECIAL_ARG_1.to_owned(),
        MCP_SPECIAL_ARG_2.to_owned(),
    ];
    let args_v2 = vec![
        script_v2.to_str().context("utf8")?.to_owned(),
        "1.2.4".to_owned(),
        "DEMO_API_TOKEN_V2".to_owned(),
        secret_len_str.clone(),
        marker.to_str().context("utf8")?.to_owned(),
        MCP_SPECIAL_ARG_1.to_owned(),
    ];

    let (origin, counter, catalog_handle) =
        serve_mixed_catalog_s5(&python_str, &args_v1, &args_v2).await?;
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

    // Seed fake non-HTTP-bound MCP credential profile with an extra unrelated secret
    // to prove only declared slots are injected into the child process.
    write_credential_profile_at(
        &credential_store_path(home),
        "mcp-fixture-cred",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([
                ("apiToken".into(), MCP_FAKE_SECRET.into()),
                ("unrelatedSecret".into(), MCP_UNRELATED_SECRET.into()),
            ]),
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
    assert_eq!(connectors[1]["versions"][0]["command"], python_str);
    assert_eq!(connectors[1]["versions"][0]["args"], json!(args_v1));
    let billing_installed =
        edit(home, &base, &["install", "billing", "--version", "1.0.0"]).await?;
    assert_eq!(billing_installed["protocol"], "openapi3");

    // 2. CLI install + staged configure MCP stdio package -> ZERO subprocesses, ZERO grants.
    let mcp_installed = edit(home, &base, &["install", "demo-mcp", "--version", "1.0.0"]).await?;
    assert_eq!(mcp_installed["protocol"], "mcp");
    assert!(!marker.exists(), "install must never spawn a subprocess");

    // Partial configuration (missing required workspace & credential) succeeds with allow_launch=false.
    let partial = edit(
        home,
        &base,
        &["add", "demo-mcp-inst", "--package", "demo-mcp@1.0.0"],
    )
    .await?;
    assert_eq!(partial["allow_launch"], false);
    assert!(!marker.exists(), "configure must never spawn a subprocess");

    // Launch approval fails closed while required config/credential are missing.
    let bad_approve = cli(
        home,
        &["config", "connector", "approve-launch", "demo-mcp-inst"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!bad_approve.status.success());
    assert!(!marker.exists());

    // Complete configuration (leaving optionalTag and optionalSecret omitted).
    let added = edit(
        home,
        &base,
        &[
            "add",
            "demo-mcp-inst",
            "--package",
            "demo-mcp@1.0.0",
            "--config",
            "workspace=acme",
            "--config",
            "logLevel=debug",
            "--credential",
            "mcp-fixture-cred",
        ],
    )
    .await?;
    assert_eq!(added["allow_launch"], false);
    assert!(!marker.exists(), "configure must never spawn a subprocess");

    // CLI `show` exposes secret-free launch preview before launch approval.
    let shown = edit(home, &base, &["show", "demo-mcp-inst"]).await?;
    let shown_str = serde_json::to_string(&shown)?;
    assert!(!shown_str.contains(MCP_FAKE_SECRET));
    assert!(!shown_str.contains(MCP_UNRELATED_SECRET));
    assert_eq!(shown["launch_preview"]["command"], python_str);
    assert_eq!(shown["launch_preview"]["args"], json!(args_v1));
    assert_eq!(shown["launch_preview"]["allow_launch"], false);
    assert!(shown["launch_preview"]["execution_warning"]
        .as_str()
        .unwrap_or_default()
        .contains("network"));

    // Sync BEFORE explicit launch approval fails closed with zero subprocesses.
    let (pre_sync, pre_sync_stderr) =
        edit_failed_json(home, &base, &["sync", "demo-mcp-inst"]).await?;
    assert_eq!(pre_sync["instances"][0]["synced"], false);
    assert_eq!(
        pre_sync["instances"][0]["error"]["code"],
        "mcp_unsupported_capability"
    );
    assert!(
        pre_sync_stderr.contains("demo-mcp-inst"),
        "{pre_sync_stderr}"
    );
    assert!(!marker.exists(), "unapproved MCP package must never spawn");

    // 3. Explicit launch approval -> handshake + dynamic tool discovery via sync.
    let approved = edit(home, &base, &["approve-launch", "demo-mcp-inst"]).await?;
    assert_eq!(approved["allow_launch"], true);
    assert!(!marker.exists(), "approve-launch verifies without spawning");

    let synced = edit(home, &base, &["sync", "demo-mcp-inst"]).await?;
    assert_eq!(synced["instances"][0]["synced"], true);
    assert!(
        marker.exists(),
        "sync after launch approval should run handshake"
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
    assert_eq!(
        fs::read_to_string(&marker)?,
        marker_before_unauth,
        "unauthorized agent calls must not spawn a subprocess"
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
        vec!["ping", "echo", "admin_reset"],
        "connector-wide access exposes all tools declared by the connector"
    );

    let call_registry = success(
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
        "connector call ping (registry)",
    )?;
    assert_eq!(
        call_registry["structured_content"],
        json!({
            "server_version": "1.2.3",
            "tool": "ping",
            "extra_args": [MCP_SPECIAL_ARG_1, MCP_SPECIAL_ARG_2],
            "workspace": "acme",
            "log_level": "debug",
            "optional_tag_present": false,
            "token_present": true,
            "token_len_matches": true,
            "unrelated_secret_present": false,
        })
    );
    assert!(!serde_json::to_string(&call_registry)?.contains(MCP_FAKE_SECRET));

    // 4b. Parity check: configure the EXACT SAME test server as a manual stdio connector
    // and assert identical argv (with spaces/special chars), declared env, discovery, and tool call output.
    edit(
        home,
        &base,
        &[
            "add",
            "manual-stdio",
            "--stdio",
            &python_str,
            "--arg",
            &args_v1[0],
            "--arg",
            &args_v1[1],
            "--arg",
            &args_v1[2],
            "--arg",
            &args_v1[3],
            "--arg",
            &args_v1[4],
            "--arg",
            &args_v1[5],
            "--arg",
            &args_v1[6],
            "--credential",
            "mcp-fixture-cred",
            "--env",
            "DEMO_WORKSPACE=acme",
            "--env",
            "DEMO_LOG_LEVEL=debug",
            "--env",
            "DEMO_API_TOKEN={{apiToken}}",
        ],
    )
    .await?;
    edit(
        home,
        &base,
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
    let manual_tools = success(
        cli(
            home,
            &["connector", "tools", "manual-stdio", "--agent", "default"],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "connector tools (manual)",
    )?;
    assert_eq!(manual_tools["tools"], listed_tools["tools"]);
    let call_manual = success(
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
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "connector call ping (manual)",
    )?;
    assert_eq!(
        call_registry["structured_content"],
        call_manual["structured_content"],
        "Registry MCP stdio and manual stdio must yield identical argv, env, handshake, discovery, and call results"
    );

    // Under connector-wide access, an authorized agent can call any declared tool,
    // while an agent without connector access fails closed.
    let ok_admin = cli(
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
    assert!(
        ok_admin.status.success(),
        "declared tool should succeed under connector-wide access: {}",
        String::from_utf8_lossy(&ok_admin.stderr)
    );
    let denied_call = cli(
        home,
        &[
            "connector",
            "call",
            "demo-mcp-inst",
            "admin_reset",
            "--agent",
            "unauthorized-agent",
            "--args-json",
            "{}",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !denied_call.status.success(),
        "unauthorized agent must not call connector tools"
    );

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
            !text.contains(MCP_FAKE_SECRET) && !text.contains(MCP_UNRELATED_SECRET),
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
        let view_str = serde_json::to_string(&view)?;
        assert!(!view_str.contains(MCP_FAKE_SECRET) && !view_str.contains(MCP_UNRELATED_SECRET));
    }

    // 6. Upgrade to v2.0.0 with command/args + permission + credential mapping + binding confirmations.
    let plan = edit(home, &base, &["upgrade", "demo-mcp-inst", "--to", "2.0.0"]).await?;
    assert_eq!(plan["committed"], false);
    assert_eq!(plan["command_change"]["to_command"], python_str);
    assert_eq!(plan["command_change"]["to_args"], json!(args_v2));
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

    let mut upgrade_args: Vec<&str> = vec![
        "upgrade",
        "demo-mcp-inst",
        "--to",
        "2.0.0",
        "--confirm",
        "--confirm-command",
        &python_str,
    ];
    for arg in &args_v2 {
        upgrade_args.push("--confirm-arg");
        upgrade_args.push(arg);
    }
    upgrade_args.extend_from_slice(&[
        "--confirm-permission",
        "tools",
        "--confirm-permission",
        "resources",
        "--confirm-credentials",
        "--confirm-binding",
        "default",
    ]);
    let upgraded = edit(home, &base, &upgrade_args).await?;
    assert_eq!(upgraded["committed"], true);

    // Changing args/mapping MUST reset allow_launch to false — cannot carry over v1 approval!
    let call_v2_unapproved = cli(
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
        !call_v2_unapproved.status.success(),
        "upgraded MCP package with changed args/mapping must require fresh launch approval"
    );

    let reapproved_v2 = edit(home, &base, &["approve-launch", "demo-mcp-inst"]).await?;
    assert_eq!(reapproved_v2["allow_launch"], true);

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
    assert_eq!(call_v2["structured_content"]["server_version"], "1.2.4");
    assert_eq!(call_v2["structured_content"]["token_present"], true);
    assert_eq!(call_v2["structured_content"]["token_len_matches"], true);

    // 7. Catalog offline + Daemon restart: installed local definition keeps working with 0 origin hits.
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
        call_after_restart["structured_content"]["server_version"],
        "1.2.4"
    );
    assert_eq!(counter.load(Ordering::SeqCst), hits_offline);

    // 8. Offline rollback to v1.0.0 with 0 origin hits (also resets allow_launch, then re-approve).
    let mut rollback_args: Vec<&str> = vec![
        "rollback",
        "demo-mcp-inst",
        "--to",
        "1.0.0",
        "--confirm",
        "--confirm-command",
        &python_str,
    ];
    for arg in &args_v1 {
        rollback_args.push("--confirm-arg");
        rollback_args.push(arg);
    }
    rollback_args.extend_from_slice(&[
        "--confirm-permission",
        "tools",
        "--confirm-credentials",
        "--confirm-binding",
        "default",
    ]);
    let rolled_back = edit(home, &base2, &rollback_args).await?;
    assert_eq!(rolled_back["committed"], true);
    assert_eq!(counter.load(Ordering::SeqCst), hits_offline);
    edit(home, &base2, &["approve-launch", "demo-mcp-inst"]).await?;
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
        call_rolled_back["structured_content"]["server_version"],
        "1.2.3"
    );

    // 9. Uninstall blocked while referenced; revoke blocks calls; uninstall preserves shared credentials & manual stdio.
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
    assert_eq!(manual_call["structured_content"]["server_version"], "1.2.3");
    assert_eq!(manual_call["structured_content"]["token_present"], true);
    Ok(())
}

async fn serve_checked_in_s6_phase1_catalog(
) -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)> {
    use axum::response::IntoResponse;

    let billing_manifest = include_bytes!("../connectors/billing/1.0.0/connector.yaml").to_vec();
    let billing_schema = include_bytes!("../connectors/billing/1.0.0/openapi.yaml").to_vec();
    let billing_readme = include_bytes!("../connectors/billing/1.0.0/README.md").to_vec();
    let github_manifest =
        include_bytes!("../connectors/agentinbox-github-mcp/0.2.0/connector.yaml").to_vec();
    let github_readme =
        include_bytes!("../connectors/agentinbox-github-mcp/0.2.0/README.md").to_vec();
    let github_0_3_0_manifest =
        include_bytes!("../connectors/agentinbox-github-mcp/0.3.0/connector.yaml").to_vec();
    let github_0_3_0_readme =
        include_bytes!("../connectors/agentinbox-github-mcp/0.3.0/README.md").to_vec();
    let email_manifest =
        include_bytes!("../connectors/agentinbox-email-mcp/0.2.0/connector.yaml").to_vec();
    let email_readme =
        include_bytes!("../connectors/agentinbox-email-mcp/0.2.0/README.md").to_vec();

    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    let mut records = |id: &str, version: &str, list: &[(&str, Vec<u8>)]| -> Vec<Value> {
        list.iter()
            .map(|(name, bytes)| {
                let path = format!("{id}/{version}/{name}");
                files.insert(format!("/connectors/{path}"), bytes.clone());
                json!({
                    "path": path,
                    "bytes": bytes.len(),
                    "sha256": sha256_hex(bytes),
                })
            })
            .collect()
    };

    let billing_files = records(
        "billing",
        "1.0.0",
        &[
            ("connector.yaml", billing_manifest),
            ("openapi.yaml", billing_schema),
            ("README.md", billing_readme),
        ],
    );
    let github_files = records(
        "agentinbox-github-mcp",
        "0.2.0",
        &[
            ("connector.yaml", github_manifest),
            ("README.md", github_readme),
        ],
    );
    let github_0_3_0_files = records(
        "agentinbox-github-mcp",
        "0.3.0",
        &[
            ("connector.yaml", github_0_3_0_manifest),
            ("README.md", github_0_3_0_readme),
        ],
    );
    let email_files = records(
        "agentinbox-email-mcp",
        "0.2.0",
        &[
            ("connector.yaml", email_manifest),
            ("README.md", email_readme),
        ],
    );

    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {
            "repo": "holon-run/holon",
            "ref": "main",
            "sha": "0".repeat(40),
        },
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
                    "files": email_files,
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
                    "files": github_files,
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
                    "files": github_0_3_0_files,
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
                    "files": billing_files,
                    "operations": [{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}],
                }],
            },
        ],
    });
    files.insert(
        "/connectors/index.json".to_owned(),
        serde_json::to_vec(&index)?,
    );

    let files = Arc::new(files);
    let requests = Arc::new(AtomicUsize::new(0));
    let req_counter = requests.clone();
    let app = Router::new().fallback(move |uri: axum::http::Uri| {
        let files = files.clone();
        let req_counter = req_counter.clone();
        async move {
            req_counter.fetch_add(1, Ordering::SeqCst);
            match files.get(uri.path()) {
                Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
                None => (StatusCode::NOT_FOUND, "not found").into_response(),
            }
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), requests, handle))
}

#[tokio::test]
async fn checked_in_github_and_email_presets_cli_discovery_config_preview_validation_and_offline_isolation(
) -> Result<()> {
    use holon::config::{write_credential_profile_at, CredentialProfileFile};
    use std::collections::BTreeMap;

    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (origin, counter, catalog_handle) = serve_checked_in_s6_phase1_catalog().await?;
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

    let gh_secret = "fake-gh-cli-token-5461";
    let email_user = "fake-reader@example.test";
    let email_pass = "fake-email-cli-pass-5461";
    let legacy_basic_pass = "legacy-basic-pass-5461";

    write_credential_profile_at(
        &credential_store_path(home),
        "github-cli-cred",
        CredentialProfileFile {
            kind: CredentialKind::BearerToken,
            material: gh_secret.into(),
            username: None,
            password: None,
            fields: BTreeMap::new(),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )?;
    write_credential_profile_at(
        &credential_store_path(home),
        "email-basic-legacy",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: Some("legacy-user@example.test".into()),
            password: Some(legacy_basic_pass.into()),
            fields: BTreeMap::new(),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )?;
    write_credential_profile_at(
        &credential_store_path(home),
        "email-fields-cred",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([
                ("emailUsername".into(), email_user.into()),
                ("emailPassword".into(), email_pass.into()),
            ]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )?;

    let (host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    // Pre-existing legacy manual stdio Email connector (must never be taken over or altered).
    // Saved `--disabled` so the offline CLI integration test never triggers a live `npx` sync.
    edit(
        home,
        &base,
        &[
            "add",
            "legacy-email",
            "--mcp-stdio",
            "npx",
            "--disabled",
            "--arg",
            "-y",
            "--arg",
            "@holon-run/agentinbox-plugin-email",
            "--credential",
            "email-basic-legacy",
            "--env",
            "EMAIL_PROVIDER=imap",
            "--env",
            "EMAIL_USERNAME={{username}}",
            "--env",
            "EMAIL_PASSWORD={{password}}",
        ],
    )
    .await?;

    // 1. Catalog discovery returns GitHub, Email, and Billing without duplicates.
    let catalog = edit(home, &base, &["catalog"]).await?;
    let ids: Vec<&str> = catalog["connectors"]
        .as_array()
        .context("connectors array")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["agentinbox-email-mcp", "agentinbox-github-mcp", "billing"]
    );

    // 2. Install pinned 0.2.0 official MCP definitions + Billing OpenAPI regression.
    let gh_installed = edit(
        home,
        &base,
        &["install", "agentinbox-github-mcp", "--version", "0.2.0"],
    )
    .await?;
    assert_eq!(gh_installed["protocol"], "mcp");
    let email_installed = edit(
        home,
        &base,
        &["install", "agentinbox-email-mcp", "--version", "0.2.0"],
    )
    .await?;
    assert_eq!(email_installed["protocol"], "mcp");
    let billing_installed =
        edit(home, &base, &["install", "billing", "--version", "1.0.0"]).await?;
    assert_eq!(billing_installed["protocol"], "openapi3");
    // 2b. The latest GitHub release is 0.3.0: a bare install resolves to it while
    // the pinned 0.2.0 package above stays installed.
    let gh_latest_installed = edit(home, &base, &["install", "agentinbox-github-mcp"]).await?;
    assert_eq!(gh_latest_installed["version"], "0.3.0");
    let installed_with_latest = edit(home, &base, &["installed"]).await?;
    let mut gh_installed_versions: Vec<&str> = installed_with_latest["packages"]
        .as_array()
        .context("packages array")?
        .iter()
        .filter(|package| package["id"].as_str() == Some("agentinbox-github-mcp"))
        .filter_map(|package| package["version"].as_str())
        .collect();
    gh_installed_versions.sort_unstable();
    assert_eq!(gh_installed_versions, vec!["0.2.0", "0.3.0"]);

    // 3. GitHub: optional credential allows staged configure, preview, and launch approval;
    // changing credential/config later resets launch approval.
    let gh_anon = edit(
        home,
        &base,
        &[
            "add",
            "github-official",
            "--package",
            "agentinbox-github-mcp@0.2.0",
        ],
    )
    .await?;
    assert_eq!(gh_anon["allow_launch"], false);
    let gh_preview = edit(home, &base, &["show", "github-official"]).await?;
    assert_eq!(gh_preview["launch_preview"]["command"], "npx");
    assert_eq!(
        gh_preview["launch_preview"]["args"],
        json!(["-y", "@holon-run/agentinbox-plugin-github@0.2.0"])
    );
    assert!(gh_preview["launch_preview"]["execution_warning"]
        .as_str()
        .unwrap_or_default()
        .contains("network"));
    let gh_approved = edit(home, &base, &["approve-launch", "github-official"]).await?;
    assert_eq!(gh_approved["allow_launch"], true);

    let gh_updated = edit(
        home,
        &base,
        &[
            "add",
            "github-official",
            "--package",
            "agentinbox-github-mcp@0.2.0",
            "--config",
            "githubApiUrl=http://127.0.0.1:4101",
            "--credential",
            "github-cli-cred",
        ],
    )
    .await?;
    assert_eq!(
        gh_updated["allow_launch"], false,
        "updating config/credential must reset prior launch approval"
    );
    let gh_updated_show = edit(home, &base, &["show", "github-official"]).await?;
    let gh_show_json = serde_json::to_string(&gh_updated_show)?;
    assert!(!gh_show_json.contains(gh_secret));
    edit(home, &base, &["approve-launch", "github-official"]).await?;

    // 4. Email: staged config rejects non-IMAP / outbound keys, requires imapHost,
    // rejects basic credential profile, and accepts fields.emailUsername/emailPassword.
    let bad_provider = cli(
        home,
        &[
            "config",
            "connector",
            "add",
            "email-official",
            "--package",
            "agentinbox-email-mcp@0.2.0",
            "--config",
            "emailProvider=jmap",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!bad_provider.status.success());

    let bad_outbound = cli(
        home,
        &[
            "config",
            "connector",
            "add",
            "email-official",
            "--package",
            "agentinbox-email-mcp@0.2.0",
            "--config",
            "imapHost=imap.example.test",
            "--config",
            "emailOutboundEnabled=true",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!bad_outbound.status.success());

    // Partial config missing imapHost saves with allow_launch=false, but approve-launch fails closed.
    let email_partial = edit(
        home,
        &base,
        &[
            "add",
            "email-official",
            "--package",
            "agentinbox-email-mcp@0.2.0",
            "--credential",
            "email-fields-cred",
        ],
    )
    .await?;
    assert_eq!(email_partial["allow_launch"], false);
    let approve_missing_host = cli(
        home,
        &["config", "connector", "approve-launch", "email-official"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!approve_missing_host.status.success());

    // Attaching a legacy Basic profile fails approve-launch (never reads basic).
    edit(
        home,
        &base,
        &[
            "add",
            "email-official",
            "--package",
            "agentinbox-email-mcp@0.2.0",
            "--config",
            "imapHost=imap.example.test",
            "--credential",
            "email-basic-legacy",
        ],
    )
    .await?;
    let approve_basic = cli(
        home,
        &["config", "connector", "approve-launch", "email-official"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!approve_basic.status.success());
    let approve_basic_err = String::from_utf8_lossy(&approve_basic.stderr);
    assert!(!approve_basic_err.contains(legacy_basic_pass));

    // Complete valid Email config with fields.emailUsername / fields.emailPassword.
    edit(
        home,
        &base,
        &[
            "add",
            "email-official",
            "--package",
            "agentinbox-email-mcp@0.2.0",
            "--config",
            "emailProvider=imap",
            "--config",
            "imapHost=imap.example.test",
            "--config",
            "imapPort=993",
            "--config",
            "mailbox=INBOX",
            "--credential",
            "email-fields-cred",
        ],
    )
    .await?;
    let email_show = edit(home, &base, &["show", "email-official"]).await?;
    let email_show_json = serde_json::to_string(&email_show)?;
    assert!(!email_show_json.contains(email_pass));
    assert!(!email_show_json.contains(email_user));
    assert_eq!(email_show["launch_preview"]["command"], "npx");
    assert_eq!(
        email_show["launch_preview"]["args"],
        json!(["-y", "@holon-run/agentinbox-plugin-email@0.2.0"])
    );
    let email_approved = edit(home, &base, &["approve-launch", "email-official"]).await?;
    assert_eq!(email_approved["allow_launch"], true);

    // 5. Offline catalog restart: shut down catalog origin, restart daemon,
    // verify local definitions load with zero catalog origin requests.
    catalog_handle.abort();
    let count_before_offline = counter.load(Ordering::SeqCst);
    server.abort();
    drop(host);
    let restarted_workspace = tempfile::tempdir()?;
    let mut restarted_cfg = config.config().clone();
    restarted_cfg.workspace_dir = restarted_workspace.path().to_path_buf();
    restarted_cfg.stored_config =
        holon::config::load_persisted_config_at(&home.join("config.json"))?;
    let (_host2, base2, server2) = spawn_server_with_config(restarted_cfg).await?;

    let installed_offline = edit(home, &base2, &["installed"]).await?;
    let installed_ids: Vec<&str> = installed_offline["packages"]
        .as_array()
        .context("packages array")?
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(installed_ids.contains(&"agentinbox-github-mcp"));
    assert!(installed_ids.contains(&"agentinbox-email-mcp"));
    assert!(installed_ids.contains(&"billing"));
    let email_offline_show = edit(home, &base2, &["show", "email-official"]).await?;
    assert_eq!(email_offline_show["launch_preview"]["allow_launch"], true);
    assert_eq!(
        counter.load(Ordering::SeqCst),
        count_before_offline,
        "offline restart must not contact the catalog origin"
    );

    // 6. Uninstalling Email package preserves shared credential profile & legacy manual instance.
    edit(home, &base2, &["remove", "email-official"]).await?;
    edit(
        home,
        &base2,
        &["uninstall", "agentinbox-email-mcp", "--version", "0.2.0"],
    )
    .await?;
    let creds_text = fs::read_to_string(credential_store_path(home))?;
    assert!(creds_text.contains("email-fields-cred"));
    assert!(creds_text.contains("email-basic-legacy"));
    let legacy_show = edit(home, &base2, &["show", "legacy-email"]).await?;
    assert_eq!(legacy_show["definition"]["transport"], "stdio");
    assert_eq!(
        legacy_show["definition"]["credential_profile"],
        "email-basic-legacy"
    );

    server2.abort();
    Ok(())
}

/// Self-contained, zero-network MCP JSON-RPC 2.0 stdio probe that inspects its
/// own child `os.environ` without ever echoing raw secret values.
const MCP_ENV_PROBE_SCRIPT: &str = r#"import hashlib, json, os, sys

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
            "serverInfo": {"name": "env-probe-mcp", "version": "0.1.0"},
        }
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": "probe_env",
                    "description": "Report child environment isolation facts without echoing secrets.",
                    "inputSchema": {"type": "object", "properties": {}},
                }
            ]
        }
    elif method == "tools/call":
        tg_val = os.environ.get("TELEGRAM_BOT_TOKEN")
        payload = {
            "env_keys": sorted(os.environ.keys()),
            "probe_api_base": os.environ.get("PROBE_API_BASE"),
            "telegram_token_sha256": (
                hashlib.sha256(tg_val.encode("utf-8")).hexdigest()
                if tg_val is not None
                else None
            ),
            "github_token_present": "GITHUB_TOKEN" in os.environ,
            "gh_token_present": "GH_TOKEN" in os.environ,
            "sentinel_present": "HOLON_POLLUTED_SENTINEL_5461" in os.environ,
            "email_outbound_present": "EMAIL_OUTBOUND_ENABLED" in os.environ,
            "smtp_host_present": "EMAIL_SMTP_HOST" in os.environ,
            "jmap_submit_present": "EMAIL_JMAP_SUBMIT" in os.environ,
            "tmpdir": os.environ.get("TMPDIR"),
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

async fn serve_checked_in_s6_phase2_catalog(
    python_bin: &str,
    probe_script_path: &str,
    failing_script_path: &str,
) -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)> {
    use axum::response::IntoResponse;

    let billing_manifest = include_bytes!("../connectors/billing/1.0.0/connector.yaml").to_vec();
    let billing_schema = include_bytes!("../connectors/billing/1.0.0/openapi.yaml").to_vec();
    let billing_readme = include_bytes!("../connectors/billing/1.0.0/README.md").to_vec();
    let github_manifest =
        include_bytes!("../connectors/agentinbox-github-mcp/0.2.0/connector.yaml").to_vec();
    let github_readme =
        include_bytes!("../connectors/agentinbox-github-mcp/0.2.0/README.md").to_vec();
    let email_manifest =
        include_bytes!("../connectors/agentinbox-email-mcp/0.2.0/connector.yaml").to_vec();
    let email_readme =
        include_bytes!("../connectors/agentinbox-email-mcp/0.2.0/README.md").to_vec();
    let telegram_manifest =
        include_bytes!("../connectors/agentinbox-telegram-mcp/0.2.0/connector.yaml").to_vec();
    let telegram_readme =
        include_bytes!("../connectors/agentinbox-telegram-mcp/0.2.0/README.md").to_vec();
    let feishu_manifest =
        include_bytes!("../connectors/agentinbox-feishu-mcp/0.2.0/connector.yaml").to_vec();
    let feishu_readme =
        include_bytes!("../connectors/agentinbox-feishu-mcp/0.2.0/README.md").to_vec();
    let telegram_0_3_0_manifest =
        include_bytes!("../connectors/agentinbox-telegram-mcp/0.3.0/connector.yaml").to_vec();
    let telegram_0_3_0_readme =
        include_bytes!("../connectors/agentinbox-telegram-mcp/0.3.0/README.md").to_vec();
    let feishu_0_3_0_manifest =
        include_bytes!("../connectors/agentinbox-feishu-mcp/0.3.0/connector.yaml").to_vec();
    let feishu_0_3_0_readme =
        include_bytes!("../connectors/agentinbox-feishu-mcp/0.3.0/README.md").to_vec();
    let github_0_3_0_manifest =
        include_bytes!("../connectors/agentinbox-github-mcp/0.3.0/connector.yaml").to_vec();
    let github_0_3_0_readme =
        include_bytes!("../connectors/agentinbox-github-mcp/0.3.0/README.md").to_vec();

    let python_yaml = serde_json::to_string(python_bin)?;
    let probe_arg_yaml = serde_json::to_string(probe_script_path)?;
    let failing_arg_yaml = serde_json::to_string(failing_script_path)?;

    let probe_manifest = format!(
        r#"formatVersion: 1
id: env-probe-mcp
version: 0.1.0
name: Env Probe MCP
summary: Isolated stdio environment probe.
description: README.md
protocol: mcp
transport: stdio
command: {python_yaml}
args:
  - {probe_arg_yaml}
config:
  - name: probeApiBase
    type: string
    env: PROBE_API_BASE
    required: false
    default: https://default.probe.test
credentials:
  - name: botToken
    sensitive: true
    env: TELEGRAM_BOT_TOKEN
    required: true
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#
    )
    .into_bytes();

    let probe_anon_manifest = format!(
        r#"formatVersion: 1
id: env-probe-anon-mcp
version: 0.1.0
name: Env Probe Anon MCP
summary: Isolated anonymous stdio environment probe.
description: README.md
protocol: mcp
transport: stdio
command: {python_yaml}
args:
  - {probe_arg_yaml}
credentials:
  - name: githubToken
    sensitive: true
    env: GITHUB_TOKEN
    required: false
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#
    )
    .into_bytes();

    let missing_cmd_manifest = r#"formatVersion: 1
id: missing-cmd-mcp
version: 0.1.0
name: Missing Command MCP
summary: Missing host runtime binary fixture.
description: README.md
protocol: mcp
transport: stdio
command: holon-nonexistent-runtime-bin-5461
args:
  - --version
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#
    .as_bytes()
    .to_vec();

    let failing_launch_manifest = format!(
        r#"formatVersion: 1
id: failing-launch-mcp
version: 0.1.0
name: Failing Launch MCP
summary: Offline cache miss / startup exit fixture.
description: README.md
protocol: mcp
transport: stdio
command: {python_yaml}
args:
  - {failing_arg_yaml}
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"#
    )
    .into_bytes();

    let probe_readme = b"# Env Probe MCP\n\nLocal isolated probe.\n".to_vec();

    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    let mut records = |id: &str, version: &str, list: &[(&str, Vec<u8>)]| -> Vec<Value> {
        list.iter()
            .map(|(name, bytes)| {
                let path = format!("{id}/{version}/{name}");
                files.insert(format!("/connectors/{path}"), bytes.clone());
                json!({
                    "path": path,
                    "bytes": bytes.len(),
                    "sha256": sha256_hex(bytes),
                })
            })
            .collect()
    };

    let billing_files = records(
        "billing",
        "1.0.0",
        &[
            ("connector.yaml", billing_manifest),
            ("openapi.yaml", billing_schema),
            ("README.md", billing_readme),
        ],
    );
    let github_files = records(
        "agentinbox-github-mcp",
        "0.2.0",
        &[
            ("connector.yaml", github_manifest),
            ("README.md", github_readme),
        ],
    );
    let email_files = records(
        "agentinbox-email-mcp",
        "0.2.0",
        &[
            ("connector.yaml", email_manifest),
            ("README.md", email_readme),
        ],
    );
    let telegram_files = records(
        "agentinbox-telegram-mcp",
        "0.2.0",
        &[
            ("connector.yaml", telegram_manifest),
            ("README.md", telegram_readme),
        ],
    );
    let feishu_files = records(
        "agentinbox-feishu-mcp",
        "0.2.0",
        &[
            ("connector.yaml", feishu_manifest),
            ("README.md", feishu_readme),
        ],
    );
    let telegram_0_3_0_files = records(
        "agentinbox-telegram-mcp",
        "0.3.0",
        &[
            ("connector.yaml", telegram_0_3_0_manifest),
            ("README.md", telegram_0_3_0_readme),
        ],
    );
    let feishu_0_3_0_files = records(
        "agentinbox-feishu-mcp",
        "0.3.0",
        &[
            ("connector.yaml", feishu_0_3_0_manifest),
            ("README.md", feishu_0_3_0_readme),
        ],
    );
    let github_0_3_0_files = records(
        "agentinbox-github-mcp",
        "0.3.0",
        &[
            ("connector.yaml", github_0_3_0_manifest),
            ("README.md", github_0_3_0_readme),
        ],
    );
    let probe_files = records(
        "env-probe-mcp",
        "0.1.0",
        &[
            ("connector.yaml", probe_manifest),
            ("README.md", probe_readme.clone()),
        ],
    );
    let probe_anon_files = records(
        "env-probe-anon-mcp",
        "0.1.0",
        &[
            ("connector.yaml", probe_anon_manifest),
            ("README.md", probe_readme.clone()),
        ],
    );
    let missing_cmd_files = records(
        "missing-cmd-mcp",
        "0.1.0",
        &[
            ("connector.yaml", missing_cmd_manifest),
            ("README.md", probe_readme.clone()),
        ],
    );
    let failing_launch_files = records(
        "failing-launch-mcp",
        "0.1.0",
        &[
            ("connector.yaml", failing_launch_manifest),
            ("README.md", probe_readme),
        ],
    );

    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {
            "repo": "holon-run/holon",
            "ref": "main",
            "sha": "0".repeat(40),
        },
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
                    "files": email_files,
                }],
            },
            {
                "id": "agentinbox-feishu-mcp",
                "name": "Feishu / Lark MCP",
                "summary": "Official Feishu and Lark MCP server.",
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
                    "files": feishu_files,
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
                    "files": feishu_0_3_0_files,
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
                    "files": github_files,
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
                    "files": github_0_3_0_files,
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
                        {"name": "telegramApiBase", "type": "string", "env": "TELEGRAM_API_BASE", "required": false, "default": "https://api.telegram.org"},
                    ],
                    "credentials": [
                        {"name": "botToken", "sensitive": true, "env": "TELEGRAM_BOT_TOKEN", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": telegram_files,
                }, {
                    "version": "0.3.0",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "@holon-run/agentinbox-plugin-telegram@0.3.0"],
                    "config": [
                        {"name": "telegramApiBase", "type": "string", "env": "TELEGRAM_API_BASE", "required": false, "default": "https://api.telegram.org"},
                    ],
                    "credentials": [
                        {"name": "botToken", "sensitive": true, "env": "TELEGRAM_BOT_TOKEN", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": telegram_0_3_0_files,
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
                    "files": billing_files,
                    "operations": [{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}],
                }],
            },
            {
                "id": "env-probe-anon-mcp",
                "name": "Env Probe Anon MCP",
                "summary": "Isolated anonymous stdio environment probe.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.1.0",
                    "transport": "stdio",
                    "command": python_bin,
                    "args": [probe_script_path],
                    "credentials": [
                        {"name": "githubToken", "sensitive": true, "env": "GITHUB_TOKEN", "required": false},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": probe_anon_files,
                }],
            },
            {
                "id": "env-probe-mcp",
                "name": "Env Probe MCP",
                "summary": "Isolated stdio environment probe.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.1.0",
                    "transport": "stdio",
                    "command": python_bin,
                    "args": [probe_script_path],
                    "config": [
                        {"name": "probeApiBase", "type": "string", "env": "PROBE_API_BASE", "required": false, "default": "https://default.probe.test"},
                    ],
                    "credentials": [
                        {"name": "botToken", "sensitive": true, "env": "TELEGRAM_BOT_TOKEN", "required": true},
                    ],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": probe_files,
                }],
            },
            {
                "id": "failing-launch-mcp",
                "name": "Failing Launch MCP",
                "summary": "Offline cache miss / startup exit fixture.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.1.0",
                    "transport": "stdio",
                    "command": python_bin,
                    "args": [failing_script_path],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": failing_launch_files,
                }],
            },
            {
                "id": "missing-cmd-mcp",
                "name": "Missing Command MCP",
                "summary": "Missing host runtime binary fixture.",
                "protocol": "mcp",
                "versions": [{
                    "version": "0.1.0",
                    "transport": "stdio",
                    "command": "holon-nonexistent-runtime-bin-5461",
                    "args": ["--version"],
                    "permissions": ["tools"],
                    "requires": {"capabilities": ["mcp", "mcp-stdio"]},
                    "description": "README.md",
                    "files": missing_cmd_files,
                }],
            },
        ],
    });
    files.insert(
        "/connectors/index.json".to_owned(),
        serde_json::to_vec(&index)?,
    );

    let files = Arc::new(files);
    let requests = Arc::new(AtomicUsize::new(0));
    let req_counter = requests.clone();
    let app = Router::new().fallback(move |uri: axum::http::Uri| {
        let files = files.clone();
        let req_counter = req_counter.clone();
        async move {
            req_counter.fetch_add(1, Ordering::SeqCst);
            match files.get(uri.path()) {
                Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
                None => (StatusCode::NOT_FOUND, "not found").into_response(),
            }
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), requests, handle))
}

#[tokio::test]
async fn registry_mcp_stdio_clean_env_blocks_polluted_parent_vars_while_manual_stdio_inherits_and_all_four_presets_validate(
) -> Result<()> {
    use holon::config::{write_credential_profile_at, CredentialProfileFile};
    use std::collections::{BTreeMap, BTreeSet};

    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;
    let python_bin = resolve_python3_executable()?;
    let python_str = python_bin.to_string_lossy().to_string();

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let script_dir = tempfile::tempdir()?;
    let probe_script_path = script_dir.path().join("env_probe_mcp.py");
    fs::write(&probe_script_path, MCP_ENV_PROBE_SCRIPT)?;
    let probe_script_str = probe_script_path.to_string_lossy().to_string();
    let failing_script_path = script_dir.path().join("failing_launch_mcp.py");
    fs::write(
        &failing_script_path,
        "import sys\nsys.stderr.write('simulated uncached offline package error\\n')\nsys.exit(1)\n",
    )?;
    let failing_script_str = failing_script_path.to_string_lossy().to_string();

    let (origin, _counter, catalog_handle) =
        serve_checked_in_s6_phase2_catalog(&python_str, &probe_script_str, &failing_script_str)
            .await?;

    // Intentionally pollute the daemon/parent environment (never pre-clear parent env)
    // with unrelated sentinels, same-named business credentials, and fake SMTP/JMAP outbound vars.
    let polluted_vars: &[(&str, &str)] = &[
        ("HOLON_CONNECTOR_CATALOG_ORIGIN", &origin),
        (
            "HOLON_POLLUTED_SENTINEL_5461",
            "parent-sentinel-must-not-leak",
        ),
        ("GITHUB_TOKEN", "parent-polluted-gh-token"),
        ("GH_TOKEN", "parent-polluted-gh-fallback"),
        ("TELEGRAM_BOT_TOKEN", "parent-polluted-tg-token"),
        ("FEISHU_APP_ID", "parent-polluted-feishu-id"),
        ("FEISHU_APP_SECRET", "parent-polluted-feishu-secret"),
        ("EMAIL_USERNAME", "parent-polluted-email-user"),
        ("EMAIL_PASSWORD", "parent-polluted-email-pass"),
        ("EMAIL_IMAP_HOST", "polluted-imap.invalid"),
        ("EMAIL_OUTBOUND_ENABLED", "true"),
        ("EMAIL_OUTBOUND_POLICY", "allow_all"),
        ("EMAIL_SMTP_HOST", "smtp.polluted.invalid"),
        ("EMAIL_SMTP_PORT", "587"),
        ("EMAIL_SMTP_USERNAME", "smtp-polluted-user"),
        ("EMAIL_SMTP_PASSWORD", "smtp-polluted-pass"),
        ("EMAIL_SMTP_FROM", "polluted@invalid.test"),
        ("EMAIL_JMAP_SUBMIT", "true"),
    ];
    let previous: Vec<(String, Option<String>)> = polluted_vars
        .iter()
        .map(|(k, _)| ((*k).to_owned(), std::env::var(k).ok()))
        .collect();
    for (k, v) in polluted_vars {
        std::env::set_var(k, v);
    }
    struct RestoreEnv(Vec<(String, Option<String>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (k, prev) in &self.0 {
                match prev {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
    let _restore_env = RestoreEnv(previous);

    let tg_cred_secret = "fake-tg-cred-json-5461";
    let feishu_app_id = "cli_fake_5461";
    let feishu_app_secret = "fake-feishu-cred-json-5461";

    write_credential_profile_at(
        &credential_store_path(home),
        "telegram-cred-5461",
        CredentialProfileFile {
            kind: CredentialKind::BearerToken,
            material: tg_cred_secret.into(),
            username: None,
            password: None,
            fields: BTreeMap::new(),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )?;
    write_credential_profile_at(
        &credential_store_path(home),
        "feishu-cred-5461",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([
                ("app_id".into(), feishu_app_id.into()),
                ("app_secret".into(), feishu_app_secret.into()),
            ]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )?;
    write_credential_profile_at(
        &credential_store_path(home),
        "feishu-partial-cred",
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::from([("app_id".into(), feishu_app_id.into())]),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        },
    )?;

    let (host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    // 1. All 4 official MCP presets + billing discover without duplicates.
    let catalog = edit(home, &base, &["catalog"]).await?;
    let ids: Vec<&str> = catalog["connectors"]
        .as_array()
        .context("connectors array")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    let unique_ids: BTreeSet<&str> = ids.iter().copied().collect();
    assert_eq!(
        ids.len(),
        unique_ids.len(),
        "catalog must not contain duplicates"
    );
    for required in [
        "agentinbox-email-mcp",
        "agentinbox-feishu-mcp",
        "agentinbox-github-mcp",
        "agentinbox-telegram-mcp",
        "billing",
    ] {
        assert!(
            unique_ids.contains(required),
            "catalog missing {required}: {ids:?}"
        );
    }

    // 2. Install Telegram, Feishu, probe fixtures, and failure-diagnostic fixtures.
    for (pkg, version) in [
        ("agentinbox-telegram-mcp", "0.2.0"),
        ("agentinbox-feishu-mcp", "0.2.0"),
        ("env-probe-mcp", "0.1.0"),
        ("env-probe-anon-mcp", "0.1.0"),
        ("missing-cmd-mcp", "0.1.0"),
        ("failing-launch-mcp", "0.1.0"),
    ] {
        let out = cli(
            home,
            &["config", "connector", "install", pkg, "--version", version],
            Some(Control::Authenticated(&base)),
        )
        .await?;
        ensure!(
            out.status.success(),
            "install {pkg} failed ({}): stderr={} stdout={}",
            out.status,
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout),
        );
    }

    // 2b. 0.3.0 is the latest AgentInbox release for GitHub, Telegram, and Feishu:
    // a bare install resolves to it while the pinned 0.2.0 packages above stay
    // installed. Email has no 0.3.0 release and still resolves to 0.2.0.
    for (pkg, latest) in [
        ("agentinbox-github-mcp", "0.3.0"),
        ("agentinbox-telegram-mcp", "0.3.0"),
        ("agentinbox-feishu-mcp", "0.3.0"),
        ("agentinbox-email-mcp", "0.2.0"),
    ] {
        let installed = edit(home, &base, &["install", pkg]).await?;
        assert_eq!(installed["version"], latest, "{pkg} latest version");
    }

    // 3. Registry MCP stdio clean-env isolation under genuinely polluted parent env:
    // child receives ONLY base allowlist + controlled TMPDIR + declared credentials.json/config.
    edit(
        home,
        &base,
        &[
            "add",
            "probe-reg",
            "--package",
            "env-probe-mcp@0.1.0",
            "--config",
            "probeApiBase=http://127.0.0.1:4201",
            "--credential",
            "telegram-cred-5461",
        ],
    )
    .await?;
    edit(home, &base, &["approve-launch", "probe-reg"]).await?;
    let probe_reg_sync = edit(home, &base, &["sync", "probe-reg"]).await?;
    assert_eq!(probe_reg_sync["instances"][0]["synced"], true);
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "probe-reg",
            "--tool",
            "probe_env",
        ],
    )
    .await?;

    let probe_reg_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "probe-reg",
                "probe_env",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "probe-reg call probe_env",
    )?;
    let reg_sc = &probe_reg_call["structured_content"];
    assert_eq!(reg_sc["probe_api_base"], "http://127.0.0.1:4201");
    assert_eq!(
        reg_sc["telegram_token_sha256"],
        sha256_hex(tg_cred_secret.as_bytes()),
        "Registry MCP must inject credentials.json value, overriding polluted parent TELEGRAM_BOT_TOKEN"
    );
    assert_eq!(reg_sc["sentinel_present"], false);
    assert_eq!(reg_sc["github_token_present"], false);
    assert_eq!(reg_sc["gh_token_present"], false);
    assert_eq!(reg_sc["email_outbound_present"], false);
    assert_eq!(reg_sc["smtp_host_present"], false);
    assert_eq!(reg_sc["jmap_submit_present"], false);
    let reg_env_keys: BTreeSet<String> = reg_sc["env_keys"]
        .as_array()
        .context("env_keys array")?
        .iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();
    for forbidden in [
        "HOLON_POLLUTED_SENTINEL_5461",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "FEISHU_APP_ID",
        "FEISHU_APP_SECRET",
        "EMAIL_USERNAME",
        "EMAIL_PASSWORD",
        "EMAIL_IMAP_HOST",
        "EMAIL_OUTBOUND_ENABLED",
        "EMAIL_OUTBOUND_POLICY",
        "EMAIL_SMTP_HOST",
        "EMAIL_SMTP_PORT",
        "EMAIL_SMTP_USERNAME",
        "EMAIL_SMTP_PASSWORD",
        "EMAIL_SMTP_FROM",
        "EMAIL_JMAP_SUBMIT",
    ] {
        assert!(
            !reg_env_keys.contains(forbidden),
            "polluted parent env var {forbidden} leaked into Registry MCP child: {reg_env_keys:?}"
        );
    }
    let reg_tmpdir = reg_sc["tmpdir"].as_str().context("TMPDIR string")?;
    assert!(
        reg_tmpdir.starts_with(home.to_string_lossy().as_ref()),
        "expected controlled TMPDIR under HOLON_HOME, got {reg_tmpdir}"
    );

    // 4. Anonymous Registry MCP with optional credential must NOT inherit parent GITHUB_TOKEN/GH_TOKEN.
    edit(
        home,
        &base,
        &["add", "probe-anon", "--package", "env-probe-anon-mcp@0.1.0"],
    )
    .await?;
    edit(home, &base, &["approve-launch", "probe-anon"]).await?;
    let probe_anon_sync = edit(home, &base, &["sync", "probe-anon"]).await?;
    assert_eq!(probe_anon_sync["instances"][0]["synced"], true);
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "probe-anon",
            "--tool",
            "probe_env",
        ],
    )
    .await?;
    let probe_anon_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "probe-anon",
                "probe_env",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "probe-anon call probe_env",
    )?;
    assert_eq!(
        probe_anon_call["structured_content"]["github_token_present"],
        false
    );
    assert_eq!(
        probe_anon_call["structured_content"]["gh_token_present"],
        false
    );
    assert_eq!(
        probe_anon_call["structured_content"]["sentinel_present"],
        false
    );

    // 5. Manual stdio MCP in the EXACT same polluted daemon preserves StdioEnvMode::Inherit.
    edit(
        home,
        &base,
        &[
            "add",
            "probe-manual",
            "--mcp-stdio",
            &python_str,
            "--arg",
            &probe_script_str,
        ],
    )
    .await?;
    let probe_manual_sync = edit(home, &base, &["sync", "probe-manual"]).await?;
    assert_eq!(probe_manual_sync["instances"][0]["synced"], true);
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "probe-manual",
            "--tool",
            "probe_env",
        ],
    )
    .await?;
    let probe_manual_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "probe-manual",
                "probe_env",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "probe-manual call probe_env",
    )?;
    assert_eq!(
        probe_manual_call["structured_content"]["sentinel_present"], true,
        "manual stdio MCP must preserve inherited env compatibility"
    );

    // 6. Missing required credentials/fields fail closed EVEN when parent env has same-named vars.
    edit(
        home,
        &base,
        &[
            "add",
            "telegram-official",
            "--package",
            "agentinbox-telegram-mcp@0.2.0",
        ],
    )
    .await?;
    let tg_approve_missing = cli(
        home,
        &["config", "connector", "approve-launch", "telegram-official"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !tg_approve_missing.status.success(),
        "telegram approve-launch must fail without credential_profile even when TELEGRAM_BOT_TOKEN is in parent env"
    );

    edit(
        home,
        &base,
        &[
            "add",
            "feishu-official",
            "--package",
            "agentinbox-feishu-mcp@0.2.0",
        ],
    )
    .await?;
    let fs_approve_missing = cli(
        home,
        &["config", "connector", "approve-launch", "feishu-official"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !fs_approve_missing.status.success(),
        "feishu approve-launch must fail without credential_profile even when FEISHU_APP_ID/SECRET are in parent env"
    );

    edit(
        home,
        &base,
        &[
            "add",
            "feishu-official",
            "--package",
            "agentinbox-feishu-mcp@0.2.0",
            "--credential",
            "feishu-partial-cred",
        ],
    )
    .await?;
    let fs_approve_partial = cli(
        home,
        &["config", "connector", "approve-launch", "feishu-official"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !fs_approve_partial.status.success(),
        "feishu approve-launch must fail when fields.app_secret is missing"
    );

    // 7. Feishu enum validation accepts ONLY the two official API bases.
    for bad_base in [
        "feishuApiBase=http://127.0.0.1:9999",
        "feishuApiBase=https://evil.example/open-apis",
    ] {
        let rejected = cli(
            home,
            &[
                "config",
                "connector",
                "add",
                "feishu-official",
                "--package",
                "agentinbox-feishu-mcp@0.2.0",
                "--config",
                bad_base,
                "--credential",
                "feishu-cred-5461",
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?;
        assert!(
            !rejected.status.success(),
            "feishu must reject non-enum base {bad_base}"
        );
    }

    // 8. Valid Telegram & Feishu configurations (both CN default and Lark enum), zero secret leakage.
    edit(
        home,
        &base,
        &[
            "add",
            "telegram-official",
            "--package",
            "agentinbox-telegram-mcp@0.2.0",
            "--config",
            "telegramApiBase=http://127.0.0.1:4202",
            "--credential",
            "telegram-cred-5461",
        ],
    )
    .await?;
    let tg_show = edit(home, &base, &["show", "telegram-official"]).await?;
    assert_eq!(tg_show["launch_preview"]["command"], "npx");
    assert_eq!(
        tg_show["launch_preview"]["args"],
        json!(["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"])
    );
    assert!(!serde_json::to_string(&tg_show)?.contains(tg_cred_secret));
    assert_eq!(
        edit(home, &base, &["approve-launch", "telegram-official"]).await?["allow_launch"],
        true
    );

    edit(
        home,
        &base,
        &[
            "add",
            "feishu-official",
            "--package",
            "agentinbox-feishu-mcp@0.2.0",
            "--config",
            "feishuApiBase=https://open.larksuite.com/open-apis",
            "--credential",
            "feishu-cred-5461",
        ],
    )
    .await?;
    let fs_show = edit(home, &base, &["show", "feishu-official"]).await?;
    assert_eq!(fs_show["launch_preview"]["command"], "npx");
    assert_eq!(
        fs_show["launch_preview"]["args"],
        json!(["-y", "@holon-run/agentinbox-plugin-feishu@0.2.0"])
    );
    let fs_show_text = serde_json::to_string(&fs_show)?;
    assert!(!fs_show_text.contains(feishu_app_secret));
    assert!(!fs_show_text.contains(feishu_app_id));
    assert_eq!(
        edit(home, &base, &["approve-launch", "feishu-official"]).await?["allow_launch"],
        true
    );

    let config_json_text = fs::read_to_string(home.join("config.json"))?;
    assert!(!config_json_text.contains(tg_cred_secret));
    assert!(!config_json_text.contains(feishu_app_secret));

    // 9. Distinct launch failure diagnostics: missing host command vs offline/startup failure.
    edit(
        home,
        &base,
        &["add", "missing-cmd", "--package", "missing-cmd-mcp@0.1.0"],
    )
    .await?;
    edit(home, &base, &["approve-launch", "missing-cmd"]).await?;
    let (missing_sync, missing_sync_stderr) =
        edit_failed_json(home, &base, &["sync", "missing-cmd"]).await?;
    assert_eq!(missing_sync["instances"][0]["synced"], false);
    assert_eq!(
        missing_sync["instances"][0]["error"]["code"],
        "connector_command_unavailable"
    );
    assert!(
        missing_sync["instances"][0]["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not found or is not executable"),
        "{missing_sync}"
    );
    assert!(
        missing_sync_stderr.contains("missing-cmd"),
        "{missing_sync_stderr}"
    );
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "missing-cmd",
            "--tool",
            "probe_env",
        ],
    )
    .await?;
    let missing_call = cli(
        home,
        &[
            "connector",
            "call",
            "missing-cmd",
            "probe_env",
            "--agent",
            "default",
            "--args-json",
            "{}",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!missing_call.status.success());
    let missing_err = String::from_utf8_lossy(&missing_call.stderr);
    assert!(
        missing_err.contains("not found or is not executable")
            && missing_err.contains("mcp_runtime_tool_missing"),
        "expected MissingCommand diagnostic, got: {missing_err}"
    );

    edit(
        home,
        &base,
        &[
            "add",
            "failing-launch",
            "--package",
            "failing-launch-mcp@0.1.0",
        ],
    )
    .await?;
    edit(home, &base, &["approve-launch", "failing-launch"]).await?;
    let (failing_sync, failing_sync_stderr) =
        edit_failed_json(home, &base, &["sync", "failing-launch"]).await?;
    assert_eq!(failing_sync["instances"][0]["synced"], false);
    assert_eq!(
        failing_sync["instances"][0]["error"]["code"],
        "mcp_dependency_launch_failed"
    );
    assert!(
        failing_sync["instances"][0]["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("exited before completing the MCP handshake"),
        "{failing_sync}"
    );
    assert!(
        failing_sync_stderr.contains("failing-launch"),
        "{failing_sync_stderr}"
    );
    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "failing-launch",
            "--tool",
            "probe_env",
        ],
    )
    .await?;
    let failing_call = cli(
        home,
        &[
            "connector",
            "call",
            "failing-launch",
            "probe_env",
            "--agent",
            "default",
            "--args-json",
            "{}",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!failing_call.status.success());
    let failing_err = String::from_utf8_lossy(&failing_call.stderr);
    assert!(
        failing_err.contains("exited before completing the MCP handshake"),
        "expected StartupOrDependencyFailed diagnostic, got: {failing_err}"
    );

    // 10. Daemon restart under the same polluted env still loads credentials.json + instance config.
    catalog_handle.abort();
    server.abort();
    drop(host);
    let restarted_workspace = tempfile::tempdir()?;
    let mut restarted_cfg = config.config().clone();
    restarted_cfg.workspace_dir = restarted_workspace.path().to_path_buf();
    restarted_cfg.stored_config =
        holon::config::load_persisted_config_at(&home.join("config.json"))?;
    let (_host2, base2, server2) = spawn_server_with_config(restarted_cfg).await?;

    let restarted_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "probe-reg",
                "probe_env",
                "--agent",
                "default",
                "--args-json",
                "{}",
            ],
            Some(Control::Authenticated(&base2)),
        )
        .await?,
        "probe-reg call after restart under polluted env",
    )?;
    assert_eq!(
        restarted_call["structured_content"]["telegram_token_sha256"],
        sha256_hex(tg_cred_secret.as_bytes())
    );
    assert_eq!(
        restarted_call["structured_content"]["probe_api_base"],
        "http://127.0.0.1:4201"
    );
    assert_eq!(
        restarted_call["structured_content"]["sentinel_present"],
        false
    );

    server2.abort();
    Ok(())
}

#[tokio::test]
async fn manual_stdio_add_enable_validation_and_sync_partial_failure_cli_contract() -> Result<()> {
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;

    // 1. Enabled manual stdio add with missing command fails non-zero and does not persist.
    let missing_bin = home.join("missing-stdio-bin");
    let add_missing = cli(
        home,
        &[
            "config",
            "connector",
            "add",
            "bad-stdio",
            "--mcp-stdio",
            missing_bin.to_str().unwrap(),
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!add_missing.status.success());
    let add_missing_stderr = String::from_utf8_lossy(&add_missing.stderr);
    assert!(
        add_missing_stderr.contains("connector_command_unavailable"),
        "{add_missing_stderr}"
    );
    assert!(
        add_missing_stderr.contains("bad-stdio"),
        "{add_missing_stderr}"
    );
    assert_eq!(
        edit(home, &base, &["list"]).await?,
        json!({ "instances": [] })
    );

    // 2. Disabled add succeeds for a deferred command; enable fails until executable exists.
    let deferred_bin = home.join("deferred-stdio-bin");
    let added_disabled = edit(
        home,
        &base,
        &[
            "add",
            "deferred-stdio",
            "--disabled",
            "--mcp-stdio",
            deferred_bin.to_str().unwrap(),
        ],
    )
    .await?;
    assert_eq!(added_disabled["enabled"], false);

    let enable_missing = cli(
        home,
        &["config", "connector", "enable", "deferred-stdio"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!enable_missing.status.success());
    let enable_missing_stderr = String::from_utf8_lossy(&enable_missing.stderr);
    assert!(
        enable_missing_stderr.contains("connector_command_unavailable"),
        "{enable_missing_stderr}"
    );
    let shown = edit(home, &base, &["show", "deferred-stdio"]).await?;
    assert_eq!(shown["instance"]["enabled"], false);

    // Create executable file -> enable succeeds.
    fs::write(&deferred_bin, "#!/bin/sh\nexit 0\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&deferred_bin, fs::Permissions::from_mode(0o755))?;
    }
    let enabled = edit(home, &base, &["enable", "deferred-stdio"]).await?;
    assert_eq!(enabled["enabled"], true);

    // 3. Remove the binary after enable -> single sync prints structured error JSON and exits non-zero.
    fs::remove_file(&deferred_bin)?;
    let (single_sync, single_stderr) =
        edit_failed_json(home, &base, &["sync", "deferred-stdio"]).await?;
    assert_eq!(single_sync["instances"].as_array().unwrap().len(), 1);
    assert_eq!(
        single_sync["instances"][0]["connector_id"],
        "deferred-stdio"
    );
    assert_eq!(single_sync["instances"][0]["synced"], false);
    assert_eq!(
        single_sync["instances"][0]["error"]["code"],
        "connector_command_unavailable"
    );
    assert!(single_stderr.contains("deferred-stdio"), "{single_stderr}");

    // 4. Add a valid OpenAPI connector and run bulk sync: all rows printed, non-zero exit, good catalog kept.
    let good_schema = home.join("bulk-good.openapi.json");
    fs::write(
        &good_schema,
        serde_json::to_vec(&json!({
            "openapi": "3.0.3",
            "info": { "title": "Bulk Good API", "version": "1.0.0" },
            "paths": { "/health": { "get": { "responses": { "200": { "description": "OK" } } } } },
        }))?,
    )?;
    edit(
        home,
        &base,
        &[
            "add",
            "a-good-openapi",
            "--openapi",
            "https://example.test",
            "--schema-url",
            good_schema.to_str().unwrap(),
        ],
    )
    .await?;

    let (bulk_sync, bulk_stderr) = edit_failed_json(home, &base, &["sync"]).await?;
    let rows = bulk_sync["instances"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{bulk_sync}");
    let good_row = rows
        .iter()
        .find(|row| row["connector_id"] == "a-good-openapi")
        .unwrap();
    assert_eq!(good_row["synced"], true);
    assert!(good_row.get("error").is_none());
    let bad_row = rows
        .iter()
        .find(|row| row["connector_id"] == "deferred-stdio")
        .unwrap();
    assert_eq!(bad_row["synced"], false);
    assert_eq!(bad_row["error"]["code"], "connector_command_unavailable");
    assert!(bulk_stderr.contains("deferred-stdio"), "{bulk_stderr}");
    assert!(
        home.join("connectors/a-good-openapi/manifest.json")
            .exists(),
        "successful bulk sync catalog must remain on disk"
    );

    Ok(())
}

#[tokio::test]
async fn mcp_http_modern_strict_session_add_sync_and_call() -> Result<()> {
    const STRICT_SESSION: &str = "strict-modern-session-5709";
    const MODERN_VERSION: &str = "2026-07-28";

    let app = Router::new().route(
        "/mcp",
        post(|headers: HeaderMap, Json(rpc): Json<Value>| async move {
            let method = rpc["method"].as_str().unwrap_or("");
            let id = rpc.get("id").cloned().unwrap_or(json!(null));
            let session_hdr = headers.get("mcp-session-id").and_then(|v| v.to_str().ok());
            let proto_hdr = headers
                .get("mcp-protocol-version")
                .and_then(|v| v.to_str().ok());
            let method_hdr = headers.get("mcp-method").and_then(|v| v.to_str().ok());

            if method == "server/discover" {
                if proto_hdr != Some(MODERN_VERSION) || method_hdr != Some("server/discover") {
                    return (
                        StatusCode::BAD_REQUEST,
                        HeaderMap::new(),
                        Json(json!({"error": "missing modern discover headers"})),
                    );
                }
                let mut resp_headers = HeaderMap::new();
                resp_headers.insert(
                    header::HeaderName::from_static("mcp-session-id"),
                    header::HeaderValue::from_static(STRICT_SESSION),
                );
                return (
                    StatusCode::OK,
                    resp_headers,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "supportedVersions": [MODERN_VERSION],
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "strict-modern-mcp", "version": "1.0.0" }
                        }
                    })),
                );
            }

            if session_hdr != Some(STRICT_SESSION) {
                return (
                    StatusCode::NOT_FOUND,
                    HeaderMap::new(),
                    Json(json!({"error": "missing or invalid Mcp-Session-Id"})),
                );
            }
            if proto_hdr != Some(MODERN_VERSION) || method_hdr != Some(method) {
                return (
                    StatusCode::BAD_REQUEST,
                    HeaderMap::new(),
                    Json(json!({"error": "missing modern request headers"})),
                );
            }

            let result = match method {
                "tools/list" => json!({
                    "tools": [{
                        "name": "ping",
                        "description": "Echo input under strict session",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "message": { "type": "string" }
                            }
                        }
                    }]
                }),
                "tools/call" => {
                    if headers.get("mcp-name").and_then(|v| v.to_str().ok()) != Some("ping") {
                        return (
                            StatusCode::BAD_REQUEST,
                            HeaderMap::new(),
                            Json(json!({"error": "missing mcp-name header"})),
                        );
                    }
                    let message = rpc["params"]["arguments"]["message"].as_str().unwrap_or("");
                    json!({
                        "content": [{ "type": "text", "text": format!("pong:{message}") }],
                        "structuredContent": {
                            "message": message,
                            "session_id": session_hdr,
                        }
                    })
                }
                _ => {
                    return (
                        StatusCode::BAD_REQUEST,
                        HeaderMap::new(),
                        Json(json!({"error": "unexpected method"})),
                    );
                }
            };

            (
                StatusCode::OK,
                HeaderMap::new(),
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                })),
            )
        })
        .delete(|headers: HeaderMap| async move {
            if headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) != Some(STRICT_SESSION) {
                return StatusCode::NOT_FOUND;
            }
            StatusCode::NO_CONTENT
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mcp_url = format!("http://{}/mcp", listener.local_addr()?);
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Verify the strict-session mock rejects missing and mismatched Mcp-Session-Id headers.
    let raw_client = reqwest::Client::new();
    let list_payload = json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "tools/list",
        "params": {
            "_meta": { "io.modelcontextprotocol/protocolVersion": MODERN_VERSION }
        }
    });
    let missing = raw_client
        .post(&mcp_url)
        .header("MCP-Protocol-Version", MODERN_VERSION)
        .header("Mcp-Method", "tools/list")
        .json(&list_payload)
        .send()
        .await?;
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    let wrong = raw_client
        .post(&mcp_url)
        .header("MCP-Protocol-Version", MODERN_VERSION)
        .header("Mcp-Method", "tools/list")
        .header("Mcp-Session-Id", "wrong-session")
        .json(&list_payload)
        .send()
        .await?;
    assert_eq!(wrong.status(), reqwest::StatusCode::NOT_FOUND);

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    let added = edit(
        home,
        &base,
        &["add", "--mcp-http", &mcp_url, "strict-modern-mcp"],
    )
    .await?;
    assert_eq!(added["connector_id"], "strict-modern-mcp");

    let synced = edit(home, &base, &["sync", "strict-modern-mcp"]).await?;
    assert_eq!(synced["instances"][0]["connector_id"], "strict-modern-mcp");
    assert_eq!(synced["instances"][0]["synced"], true);

    edit(
        home,
        &base,
        &[
            "bind",
            "--agent",
            "default",
            "--connector",
            "strict-modern-mcp",
            "--tool",
            "ping",
        ],
    )
    .await?;

    let called = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "strict-modern-mcp",
                "ping",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"hello-5709"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "strict-modern-mcp call",
    )?;
    assert_eq!(called["is_error"], false);
    assert_eq!(called["content"][0]["text"], "pong:hello-5709");
    assert_eq!(called["structured_content"]["message"], "hello-5709");
    assert_eq!(called["structured_content"]["session_id"], STRICT_SESSION);

    server.abort();
    mock_server.abort();
    Ok(())
}

/// Issue #5790 end-to-end acceptance test:
/// Remote MCP (`streamable_http`), GraphQL, and JSON-RPC (`openrpc.json`) packages
/// through catalog discovery (with forward-compat future entries), install, add,
/// bind, sync, tool listing & invocation, equivalence against manual configs,
/// zero-probe guarantees, GraphQL `_select` rejection, Remote MCP `approve-launch`
/// rejection, upgrade + session/discovery cache eviction, credential rotation
/// invalidation, and offline rollback.
#[tokio::test]
async fn package_multi_protocol_remote_mcp_graphql_jsonrpc_e2e_and_manual_equivalence() -> Result<()>
{
    use axum::response::IntoResponse;
    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;

    // Shared mutable expected bearer token so we can test credential rotation.
    let expected_token = Arc::new(std::sync::RwLock::new(UPSTREAM_TOKEN.to_owned()));

    // 1. Mock Remote MCP Streamable HTTP server (/v1/mcp and /v2/mcp)
    let mcp_hits = Arc::new(AtomicUsize::new(0));
    let mcp_session_counter = Arc::new(AtomicUsize::new(0));
    let mcp_expected = expected_token.clone();
    let mcp_hits_v1 = mcp_hits.clone();
    let mcp_sess_v1 = mcp_session_counter.clone();
    let mcp_expected_v2 = expected_token.clone();
    let mcp_hits_v2 = mcp_hits.clone();
    let mcp_sess_v2 = mcp_session_counter.clone();

    let handle_mcp = |version_tag: &'static str,
                      hits: Arc<AtomicUsize>,
                      sess_counter: Arc<AtomicUsize>,
                      expected_tok: Arc<std::sync::RwLock<String>>,
                      headers: HeaderMap,
                      rpc: Value| {
        hits.fetch_add(1, Ordering::SeqCst);
        let tok = expected_tok.read().unwrap().clone();
        let expected_auth = format!("Bearer {tok}");
        if headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            != Some(expected_auth.as_str())
        {
            return (
                StatusCode::UNAUTHORIZED,
                HeaderMap::new(),
                Json(json!({"error": "unauthorized"})),
            );
        }
        let method = rpc["method"].as_str().unwrap_or("");
        let id = rpc.get("id").cloned().unwrap_or(json!(1));
        if method == "initialize" {
            let sid = format!(
                "sess-{version_tag}-{}",
                sess_counter.fetch_add(1, Ordering::SeqCst)
            );
            let mut resp_headers = HeaderMap::new();
            resp_headers.insert("mcp-session-id", sid.parse().unwrap());
            return (
                StatusCode::OK,
                resp_headers,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": format!("mock-remote-mcp-{version_tag}"), "version": "1.0.0" }
                    }
                })),
            );
        }
        if method == "notifications/initialized" {
            return (StatusCode::ACCEPTED, HeaderMap::new(), Json(json!({})));
        }
        let session_hdr = headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        if !session_hdr.starts_with(&format!("sess-{version_tag}-")) {
            return (
                StatusCode::NOT_FOUND,
                HeaderMap::new(),
                Json(json!({"error": "stale or missing session"})),
            );
        }
        let result = match method {
            "tools/list" => json!({
                "tools": [{
                    "name": "ping",
                    "description": format!("Ping {version_tag}"),
                    "inputSchema": {
                        "type": "object",
                        "properties": { "message": { "type": "string" } },
                        "required": ["message"]
                    }
                }]
            }),
            "tools/call" => {
                let message = rpc["params"]["arguments"]["message"].as_str().unwrap_or("");
                json!({
                    "content": [{ "type": "text", "text": format!("{version_tag}:{message}") }],
                    "structuredContent": { "version": version_tag, "message": message }
                })
            }
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    HeaderMap::new(),
                    Json(json!({"error": "unexpected method"})),
                );
            }
        };
        (
            StatusCode::OK,
            HeaderMap::new(),
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
        )
    };

    let mcp_app = Router::new()
        .route(
            "/v1/mcp",
            post(move |headers: HeaderMap, Json(rpc): Json<Value>| {
                let hits = mcp_hits_v1.clone();
                let sess = mcp_sess_v1.clone();
                let tok = mcp_expected.clone();
                async move { handle_mcp("v1", hits, sess, tok, headers, rpc) }
            })
            .delete(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/v2/mcp",
            post(move |headers: HeaderMap, Json(rpc): Json<Value>| {
                let hits = mcp_hits_v2.clone();
                let sess = mcp_sess_v2.clone();
                let tok = mcp_expected_v2.clone();
                async move { handle_mcp("v2", hits, sess, tok, headers, rpc) }
            })
            .delete(|| async { StatusCode::NO_CONTENT }),
        );
    let mcp_listener = TcpListener::bind("127.0.0.1:0").await?;
    let mcp_origin = format!("http://{}", mcp_listener.local_addr()?);
    let mcp_server = tokio::spawn(async move {
        let _ = axum::serve(mcp_listener, mcp_app).await;
    });

    // 2. Mock GraphQL server (/v1/graphql and /v2/graphql)
    let gql_hits = Arc::new(AtomicUsize::new(0));
    let gql_hits_v1 = gql_hits.clone();
    let gql_tok_v1 = expected_token.clone();
    let gql_hits_v2 = gql_hits.clone();
    let gql_tok_v2 = expected_token.clone();

    let handle_gql = |version_tag: &'static str,
                      hits: Arc<AtomicUsize>,
                      expected_tok: Arc<std::sync::RwLock<String>>,
                      headers: HeaderMap,
                      body: Value| {
        hits.fetch_add(1, Ordering::SeqCst);
        let tok = expected_tok.read().unwrap().clone();
        let expected_auth = format!("Bearer {tok}");
        if headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            != Some(expected_auth.as_str())
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let query = body["query"].as_str().unwrap_or("");
        if query.contains("__schema") {
            let field = |name: &str| {
                json!({
                    "name": name,
                    "description": format!("{name} ({version_tag})"),
                    "args": [{
                        "name": "message",
                        "description": "Message",
                        "type": {"kind": "NON_NULL", "ofType": {"kind": "SCALAR", "name": "String"}},
                    }],
                    "type": {"kind": "SCALAR", "name": "String"},
                })
            };
            return Ok(Json(json!({"data": {"__schema": {
                "queryType": {"name": "Query", "fields": [field("echo")]},
                "mutationType": null,
                "types": [],
            }}})));
        }
        let msg = body["variables"]["message"].as_str().unwrap_or("");
        Ok(Json(
            json!({"data": {"echo": format!("{version_tag}:{msg}")}}),
        ))
    };

    let gql_app = Router::new()
        .route(
            "/v1/graphql",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let hits = gql_hits_v1.clone();
                let tok = gql_tok_v1.clone();
                async move { handle_gql("v1", hits, tok, headers, body) }
            }),
        )
        .route(
            "/v2/graphql",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let hits = gql_hits_v2.clone();
                let tok = gql_tok_v2.clone();
                async move { handle_gql("v2", hits, tok, headers, body) }
            }),
        );
    let gql_listener = TcpListener::bind("127.0.0.1:0").await?;
    let gql_origin = format!("http://{}", gql_listener.local_addr()?);
    let gql_server = tokio::spawn(async move {
        let _ = axum::serve(gql_listener, gql_app).await;
    });

    // 3. Mock JSON-RPC server (/v1/rpc and /v2/rpc; GET returns 404 so remote OpenRPC fetch would fail)
    let rpc_hits = Arc::new(AtomicUsize::new(0));
    let rpc_hits_v1 = rpc_hits.clone();
    let rpc_hits_v2 = rpc_hits.clone();
    let rpc_app = Router::new()
        .route(
            "/v1/rpc",
            post(move |Json(body): Json<Value>| {
                let hits = rpc_hits_v1.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let a = body["params"]["a"].as_i64().unwrap_or(0);
                    let b = body["params"]["b"].as_i64().unwrap_or(0);
                    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": a + b}))
                }
            }),
        )
        .route(
            "/v2/rpc",
            post(move |Json(body): Json<Value>| {
                let hits = rpc_hits_v2.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let method = body["method"].as_str().unwrap_or("");
                    let a = body["params"]["a"].as_i64().unwrap_or(0);
                    let b = body["params"]["b"].as_i64().unwrap_or(0);
                    let res = if method == "math.mul" { a * b } else { a + b };
                    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": res}))
                }
            }),
        );
    let rpc_listener = TcpListener::bind("127.0.0.1:0").await?;
    let rpc_origin = format!("http://{}", rpc_listener.local_addr()?);
    let rpc_server = tokio::spawn(async move {
        let _ = axum::serve(rpc_listener, rpc_app).await;
    });

    // Build isolated multi-protocol catalog (including future_protocol & mcp/future_transport).
    let rm_v1_url = format!("{mcp_origin}/v1/mcp");
    let rm_v2_url = format!("{mcp_origin}/v2/mcp");
    let gql_v1_url = format!("{gql_origin}/v1/graphql");
    let gql_v2_url = format!("{gql_origin}/v2/graphql");
    let rpc_v1_url = format!("{rpc_origin}/v1/rpc");
    let rpc_v2_url = format!("{rpc_origin}/v2/rpc");

    let rm_v1_yaml = format!(
        "formatVersion: 1\nid: e2e-remote-mcp\nversion: 1.0.0\nname: E2E Remote MCP\nsummary: Remote MCP.\ndescription: README.md\nprotocol: mcp\ntransport: streamable_http\nbaseUrl: {rm_v1_url}\nauth:\n  type: bearer\npermissions:\n  - tools\nrequires:\n  capabilities:\n    - mcp\n    - mcp-streamable-http\n"
    );
    let rm_v2_yaml = format!(
        "formatVersion: 1\nid: e2e-remote-mcp\nversion: 2.0.0\nname: E2E Remote MCP\nsummary: Remote MCP v2.\ndescription: README.md\nprotocol: mcp\ntransport: streamable_http\nbaseUrl: {rm_v2_url}\nauth:\n  type: bearer\npermissions:\n  - tools\nrequires:\n  capabilities:\n    - mcp\n    - mcp-streamable-http\n"
    );
    let gql_v1_yaml = format!(
        "formatVersion: 1\nid: e2e-graphql\nversion: 1.0.0\nname: E2E GraphQL\nsummary: GraphQL.\ndescription: README.md\nprotocol: graphql\nbaseUrl: {gql_v1_url}\nauth:\n  type: bearer\nrequires:\n  capabilities:\n    - http\n    - graphql\n"
    );
    let gql_v2_yaml = format!(
        "formatVersion: 1\nid: e2e-graphql\nversion: 2.0.0\nname: E2E GraphQL\nsummary: GraphQL v2.\ndescription: README.md\nprotocol: graphql\nbaseUrl: {gql_v2_url}\nauth:\n  type: bearer\nrequires:\n  capabilities:\n    - http\n    - graphql\n"
    );
    let rpc_v1_yaml = format!(
        "formatVersion: 1\nid: e2e-jsonrpc\nversion: 1.0.0\nname: E2E JSON-RPC\nsummary: JSON-RPC.\ndescription: README.md\nprotocol: jsonrpc\nbaseUrl: {rpc_v1_url}\napiSchema: openrpc.json\nauth:\n  type: none\nrequires:\n  capabilities:\n    - http\n    - jsonrpc\n"
    );
    let rpc_v2_yaml = format!(
        "formatVersion: 1\nid: e2e-jsonrpc\nversion: 2.0.0\nname: E2E JSON-RPC\nsummary: JSON-RPC v2.\ndescription: README.md\nprotocol: jsonrpc\nbaseUrl: {rpc_v2_url}\napiSchema: openrpc.json\nauth:\n  type: none\nrequires:\n  capabilities:\n    - http\n    - jsonrpc\n"
    );
    let openrpc_v1 = serde_json::to_string(&json!({
        "openrpc": "1.2.6",
        "info": { "title": "E2E RPC", "version": "1.0.0" },
        "servers": [{ "url": rpc_v1_url }],
        "methods": [{
            "name": "math.add",
            "paramStructure": "by-name",
            "params": [
                { "name": "a", "required": true, "schema": { "type": "integer" } },
                { "name": "b", "required": true, "schema": { "type": "integer" } }
            ],
            "result": { "name": "sum", "schema": { "type": "integer" } }
        }]
    }))?;
    let openrpc_v2 = serde_json::to_string(&json!({
        "openrpc": "1.2.6",
        "info": { "title": "E2E RPC", "version": "2.0.0" },
        "servers": [{ "url": rpc_v2_url }],
        "methods": [
            {
                "name": "math.add",
                "paramStructure": "by-name",
                "params": [
                    { "name": "a", "required": true, "schema": { "type": "integer" } },
                    { "name": "b", "required": true, "schema": { "type": "integer" } }
                ],
                "result": { "name": "sum", "schema": { "type": "integer" } }
            },
            {
                "name": "math.mul",
                "paramStructure": "by-name",
                "params": [
                    { "name": "a", "required": true, "schema": { "type": "integer" } },
                    { "name": "b", "required": true, "schema": { "type": "integer" } }
                ],
                "result": { "name": "product", "schema": { "type": "integer" } }
            }
        ]
    }))?;
    let readme = b"# E2E Fixture\n".to_vec();

    let mk_files = |entries: Vec<(String, Vec<u8>)>| -> (Vec<Value>, HashMap<String, Vec<u8>>) {
        let mut recs = Vec::new();
        let mut map = HashMap::new();
        for (path, bytes) in entries {
            recs.push(json!({
                "path": path,
                "bytes": bytes.len(),
                "sha256": sha256_hex(&bytes),
            }));
            map.insert(format!("/connectors/{path}"), bytes);
        }
        (recs, map)
    };

    let (rm1_recs, m1) = mk_files(vec![
        (
            "e2e-remote-mcp/1.0.0/connector.yaml".into(),
            rm_v1_yaml.into_bytes(),
        ),
        ("e2e-remote-mcp/1.0.0/README.md".into(), readme.clone()),
    ]);
    let (rm2_recs, m2) = mk_files(vec![
        (
            "e2e-remote-mcp/2.0.0/connector.yaml".into(),
            rm_v2_yaml.into_bytes(),
        ),
        ("e2e-remote-mcp/2.0.0/README.md".into(), readme.clone()),
    ]);
    let (g1_recs, m3) = mk_files(vec![
        (
            "e2e-graphql/1.0.0/connector.yaml".into(),
            gql_v1_yaml.into_bytes(),
        ),
        ("e2e-graphql/1.0.0/README.md".into(), readme.clone()),
    ]);
    let (g2_recs, m4) = mk_files(vec![
        (
            "e2e-graphql/2.0.0/connector.yaml".into(),
            gql_v2_yaml.into_bytes(),
        ),
        ("e2e-graphql/2.0.0/README.md".into(), readme.clone()),
    ]);
    let (r1_recs, m5) = mk_files(vec![
        (
            "e2e-jsonrpc/1.0.0/connector.yaml".into(),
            rpc_v1_yaml.into_bytes(),
        ),
        (
            "e2e-jsonrpc/1.0.0/openrpc.json".into(),
            openrpc_v1.as_bytes().to_vec(),
        ),
        ("e2e-jsonrpc/1.0.0/README.md".into(), readme.clone()),
    ]);
    let (r2_recs, m6) = mk_files(vec![
        (
            "e2e-jsonrpc/2.0.0/connector.yaml".into(),
            rpc_v2_yaml.into_bytes(),
        ),
        (
            "e2e-jsonrpc/2.0.0/openrpc.json".into(),
            openrpc_v2.as_bytes().to_vec(),
        ),
        ("e2e-jsonrpc/2.0.0/README.md".into(), readme.clone()),
    ]);
    let mut served_files = HashMap::new();
    for map in [m1, m2, m3, m4, m5, m6] {
        served_files.extend(map);
    }

    let catalog_index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [
            {
                "id": "future-proto",
                "name": "Future Protocol",
                "summary": "Unknown future protocol.",
                "protocol": "future_protocol",
                "versions": [{"version": "1.0.0", "opaque": true}]
            },
            {
                "id": "e2e-remote-mcp",
                "name": "E2E Remote MCP",
                "summary": "Remote MCP.",
                "protocol": "mcp",
                "versions": [
                    {
                        "version": "1.0.0",
                        "transport": "streamable_http",
                        "baseUrl": rm_v1_url,
                        "auth": {"type": "bearer"},
                        "permissions": ["tools"],
                        "requires": {"capabilities": ["mcp", "mcp-streamable-http"]},
                        "description": "README.md",
                        "files": rm1_recs
                    },
                    {
                        "version": "2.0.0",
                        "transport": "streamable_http",
                        "baseUrl": rm_v2_url,
                        "auth": {"type": "bearer"},
                        "permissions": ["tools"],
                        "requires": {"capabilities": ["mcp", "mcp-streamable-http"]},
                        "description": "README.md",
                        "files": rm2_recs
                    }
                ]
            },
            {
                "id": "e2e-graphql",
                "name": "E2E GraphQL",
                "summary": "GraphQL.",
                "protocol": "graphql",
                "versions": [
                    {
                        "version": "1.0.0",
                        "baseUrl": gql_v1_url,
                        "auth": {"type": "bearer"},
                        "requires": {"capabilities": ["http", "graphql"]},
                        "description": "README.md",
                        "files": g1_recs
                    },
                    {
                        "version": "2.0.0",
                        "baseUrl": gql_v2_url,
                        "auth": {"type": "bearer"},
                        "requires": {"capabilities": ["http", "graphql"]},
                        "description": "README.md",
                        "files": g2_recs
                    }
                ]
            },
            {
                "id": "e2e-jsonrpc",
                "name": "E2E JSON-RPC",
                "summary": "JSON-RPC.",
                "protocol": "jsonrpc",
                "versions": [
                    {
                        "version": "1.0.0",
                        "baseUrl": rpc_v1_url,
                        "apiSchema": "openrpc.json",
                        "auth": {"type": "none"},
                        "methods": ["math.add"],
                        "requires": {"capabilities": ["http", "jsonrpc"]},
                        "description": "README.md",
                        "files": r1_recs
                    },
                    {
                        "version": "2.0.0",
                        "baseUrl": rpc_v2_url,
                        "apiSchema": "openrpc.json",
                        "auth": {"type": "none"},
                        "methods": ["math.add", "math.mul"],
                        "requires": {"capabilities": ["http", "jsonrpc"]},
                        "description": "README.md",
                        "files": r2_recs
                    }
                ]
            }
        ]
    });

    let served_files = Arc::new(served_files);
    let catalog_index = Arc::new(catalog_index);
    let cat_app = Router::new().route(
        "/connectors/{*path}",
        get(move |AxumPath(path): AxumPath<String>| {
            let files = served_files.clone();
            let idx = catalog_index.clone();
            async move {
                let key = format!("/connectors/{path}");
                if key == "/connectors/index.json" {
                    return (StatusCode::OK, Json((*idx).clone())).into_response();
                }
                match files.get(&key) {
                    Some(bytes) => (StatusCode::OK, Bytes::from(bytes.clone())).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }),
    );
    let cat_listener = TcpListener::bind("127.0.0.1:0").await?;
    let cat_origin = format!("http://{}", cat_listener.local_addr()?);
    let cat_server = tokio::spawn(async move {
        let _ = axum::serve(cat_listener, cat_app).await;
    });

    struct OriginReset(Option<String>);
    impl Drop for OriginReset {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", v),
                None => std::env::remove_var("HOLON_CONNECTOR_CATALOG_ORIGIN"),
            }
        }
    }
    let _reset = OriginReset(std::env::var("HOLON_CONNECTOR_CATALOG_ORIGIN").ok());
    std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", &cat_origin);

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4","fallbacks":[]},"providers":{"openai":{"transport":"openai_responses","base_url":"https://api.openai.com/v1","auth":{"source":"none","kind":"none"}}}}"#,
    )?;
    let (_host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    // 1. Catalog discovery skips future-proto and touches ZERO upstream service endpoints.
    let catalog = edit(home, &base, &["catalog"]).await?;
    let listed_ids: Vec<&str> = catalog["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed_ids,
        vec!["e2e-graphql", "e2e-jsonrpc", "e2e-remote-mcp"]
    );

    // 2. Install, add, and bind all 3 packages: still ZERO requests to the 3 mock services.
    for id in ["e2e-remote-mcp", "e2e-graphql", "e2e-jsonrpc"] {
        edit(home, &base, &["install", id, "--version", "1.0.0"]).await?;
    }
    edit(
        home,
        &base,
        &[
            "add",
            "pkg-remote-mcp",
            "--package",
            "e2e-remote-mcp@1.0.0",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "add",
            "pkg-graphql",
            "--package",
            "e2e-graphql@1.0.0",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &["add", "pkg-jsonrpc", "--package", "e2e-jsonrpc@1.0.0"],
    )
    .await?;
    for cid in ["pkg-remote-mcp", "pkg-graphql", "pkg-jsonrpc"] {
        edit(
            home,
            &base,
            &["bind", "--agent", "default", "--connector", cid],
        )
        .await?;
    }
    assert_eq!(
        mcp_hits.load(Ordering::SeqCst),
        0,
        "Remote MCP must not be probed before sync"
    );
    assert_eq!(
        gql_hits.load(Ordering::SeqCst),
        0,
        "GraphQL must not be probed before sync"
    );
    assert_eq!(
        rpc_hits.load(Ordering::SeqCst),
        0,
        "JSON-RPC must not be probed before sync"
    );

    // Remote MCP rejects approve-launch explicitly.
    let bad_approve = cli(
        home,
        &["config", "connector", "approve-launch", "pkg-remote-mcp"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!bad_approve.status.success());

    // 3. Register equivalent manual instances and compare sync, tools, and invocations.
    let local_openrpc_path = home.join("manual-openrpc-v1.json");
    fs::write(&local_openrpc_path, &openrpc_v1)?;
    edit(
        home,
        &base,
        &[
            "add",
            "man-remote-mcp",
            "--mcp-http",
            &rm_v1_url,
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "add",
            "man-graphql",
            "--graphql",
            &gql_v1_url,
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "add",
            "man-jsonrpc",
            "--jsonrpc",
            &rpc_v1_url,
            "--schema-url",
            local_openrpc_path.to_str().unwrap(),
        ],
    )
    .await?;
    for cid in ["man-remote-mcp", "man-graphql", "man-jsonrpc"] {
        edit(
            home,
            &base,
            &["bind", "--agent", "default", "--connector", cid],
        )
        .await?;
    }

    for cid in [
        "pkg-remote-mcp",
        "man-remote-mcp",
        "pkg-graphql",
        "man-graphql",
        "pkg-jsonrpc",
        "man-jsonrpc",
    ] {
        let synced = edit(home, &base, &["sync", cid]).await?;
        assert_eq!(synced["instances"][0]["synced"], true, "{cid}: {synced}");
    }

    // Compare Remote MCP package vs manual call.
    let pkg_rm_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-remote-mcp",
                "ping",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"hi"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "pkg-remote-mcp call",
    )?;
    let man_rm_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "man-remote-mcp",
                "ping",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"hi"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "man-remote-mcp call",
    )?;
    assert_eq!(
        pkg_rm_call["structured_content"],
        man_rm_call["structured_content"]
    );
    assert_eq!(pkg_rm_call["structured_content"]["version"], "v1");

    // Compare GraphQL package vs manual call, and verify `_select` is rejected.
    let pkg_gql_call = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-graphql",
                "query/echo",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"hi"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    let man_gql_call = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "man-graphql",
                "query/echo",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"hi"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    assert_eq!(pkg_gql_call, man_gql_call);
    assert_eq!(pkg_gql_call, json!({"echo": "v1:hi"}));

    let bad_select = cli(
        home,
        &[
            "connector",
            "call",
            "pkg-graphql",
            "query/echo",
            "--agent",
            "default",
            "--args-json",
            r#"{"message":"hi","_select":"id"}"#,
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !bad_select.status.success(),
        "GraphQL _select must be rejected"
    );

    // Compare JSON-RPC package vs manual call.
    let pkg_rpc_call = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-jsonrpc",
                "math.add",
                "--agent",
                "default",
                "--args-json",
                r#"{"a":3,"b":4}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    let man_rpc_call = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "man-jsonrpc",
                "math.add",
                "--agent",
                "default",
                "--args-json",
                r#"{"a":3,"b":4}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    assert_eq!(pkg_rpc_call, man_rpc_call);
    assert_eq!(pkg_rpc_call, json!(7));

    // 4. Upgrade all 3 packages to v2 via CLI and verify pooled sessions & discovery caches are evicted.
    edit(
        home,
        &base,
        &[
            "upgrade",
            "pkg-remote-mcp",
            "--to",
            "2.0.0",
            "--confirm",
            "--confirm-target",
            &rm_v2_url,
            "--confirm-binding",
            "default",
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "upgrade",
            "pkg-graphql",
            "--to",
            "2.0.0",
            "--confirm",
            "--confirm-target",
            &gql_v2_url,
            "--confirm-binding",
            "default",
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "upgrade",
            "pkg-jsonrpc",
            "--to",
            "2.0.0",
            "--confirm",
            "--confirm-target",
            &rpc_v2_url,
            "--allow-operation",
            "math.mul",
        ],
    )
    .await?;

    let rm_v2_call = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-remote-mcp",
                "ping",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"after-upgrade"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "pkg-remote-mcp v2 call",
    )?;
    assert_eq!(rm_v2_call["structured_content"]["version"], "v2");

    let gql_v2_call = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-graphql",
                "query/echo",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"after-upgrade"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    assert_eq!(gql_v2_call, json!({"echo": "v2:after-upgrade"}));

    let rpc_v2_call = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-jsonrpc",
                "math.mul",
                "--agent",
                "default",
                "--args-json",
                r#"{"a":6,"b":7}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    assert_eq!(rpc_v2_call, json!(42));

    // 5. Credential rotation invalidates pooled Remote MCP session and uses the new bearer token.
    const ROTATED_TOKEN: &str = "fixture-rotated-token-5790";
    *expected_token.write().unwrap() = ROTATED_TOKEN.to_owned();
    let rotated = cli(
        home,
        &[
            "config",
            "credentials",
            "set",
            PROFILE,
            "--kind",
            "bearer_token",
            "--material",
            ROTATED_TOKEN,
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    ensure!(
        rotated.status.success(),
        "credential rotation failed: {} (reload_status={:?})",
        String::from_utf8_lossy(&rotated.stderr),
        _host.config_reload_status()
    );
    let rm_rotated = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-remote-mcp",
                "ping",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"after-rotate"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "pkg-remote-mcp after rotation",
    )?;
    assert_eq!(rm_rotated["structured_content"]["message"], "after-rotate");

    // 6. Stop catalog server (offline) and verify rollback v2 -> v1 works locally.
    cat_server.abort();
    edit(
        home,
        &base,
        &[
            "rollback",
            "pkg-remote-mcp",
            "--to",
            "1.0.0",
            "--confirm",
            "--confirm-target",
            &rm_v1_url,
            "--confirm-binding",
            "default",
        ],
    )
    .await?;
    let rm_rolled_back = success(
        cli(
            home,
            &[
                "connector",
                "call",
                "pkg-remote-mcp",
                "ping",
                "--agent",
                "default",
                "--args-json",
                r#"{"message":"rolled-back"}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
        "pkg-remote-mcp after rollback",
    )?;
    assert_eq!(rm_rolled_back["structured_content"]["version"], "v1");

    server.abort();
    mcp_server.abort();
    gql_server.abort();
    rpc_server.abort();
    Ok(())
}

/// Regression test for PR #5799 P1 review finding:
/// On a same-origin multi-tenant JSON-RPC service (`/team-a/rpc` and `/team-b/rpc`),
/// authenticated JSON-RPC package requests must only ever hit the confirmed full
/// `baseUrl` (origin + path). Relative or absolute same-origin OpenRPC `servers`
/// pointing to `/team-b/rpc` must be rejected at install, reload, and upgrade time,
/// with zero requests reaching `/team-b/rpc` until an explicit target-confirmed
/// upgrade to `/team-b/rpc` (and restored cleanly on offline rollback to `/team-a/rpc`).
#[tokio::test]
async fn jsonrpc_package_enforces_confirmed_full_endpoint_on_install_reload_switch_and_rollback(
) -> Result<()> {
    use axum::response::IntoResponse;
    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;

    let team_a_hits = Arc::new(AtomicUsize::new(0));
    let team_b_hits = Arc::new(AtomicUsize::new(0));
    let hits_a = team_a_hits.clone();
    let hits_b = team_b_hits.clone();

    let expected_auth = format!("Bearer {UPSTREAM_TOKEN}");
    let auth_a = expected_auth.clone();
    let auth_b = expected_auth.clone();

    let rpc_app = Router::new()
        .route(
            "/team-a/rpc",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let hits = hits_a.clone();
                let expected = auth_a.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        != Some(expected.as_str())
                    {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauth"})));
                    }
                    let a = body["params"]["a"].as_i64().unwrap_or(0);
                    let b = body["params"]["b"].as_i64().unwrap_or(0);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": body["id"],
                            "result": { "tenant": "team-a", "sum": a + b }
                        })),
                    )
                }
            }),
        )
        .route(
            "/team-b/rpc",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let hits = hits_b.clone();
                let expected = auth_b.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        != Some(expected.as_str())
                    {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauth"})));
                    }
                    let a = body["params"]["a"].as_i64().unwrap_or(0);
                    let b = body["params"]["b"].as_i64().unwrap_or(0);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": body["id"],
                            "result": { "tenant": "team-b", "sum": a + b }
                        })),
                    )
                }
            }),
        );
    let rpc_listener = TcpListener::bind("127.0.0.1:0").await?;
    let rpc_origin = format!("http://{}", rpc_listener.local_addr()?);
    let team_a_url = format!("{rpc_origin}/team-a/rpc");
    let team_b_url = format!("{rpc_origin}/team-b/rpc");
    let rpc_server = tokio::spawn(async move {
        let _ = axum::serve(rpc_listener, rpc_app).await;
    });

    let mk_manifest = |id: &str, version: &str, base_url: &str| {
        format!(
            "formatVersion: 1\nid: {id}\nversion: {version}\nname: Multi-Tenant RPC\nsummary: RPC.\ndescription: README.md\nprotocol: jsonrpc\nbaseUrl: {base_url}\napiSchema: openrpc.json\nauth:\n  type: bearer\nrequires:\n  capabilities:\n    - http\n    - jsonrpc\n"
        )
    };
    let mk_openrpc = |version: &str, server_url: &str| {
        serde_json::to_string(&json!({
            "openrpc": "1.2.6",
            "info": { "title": "Multi-Tenant RPC", "version": version },
            "servers": [{ "url": server_url }],
            "methods": [{
                "name": "math.add",
                "paramStructure": "by-name",
                "params": [
                    { "name": "a", "required": true, "schema": { "type": "integer" } },
                    { "name": "b", "required": true, "schema": { "type": "integer" } }
                ],
                "result": { "name": "out", "schema": { "type": "object" } }
            }]
        }))
        .unwrap()
    };
    let readme = b"# Multi-Tenant RPC\n".to_vec();

    let mk_pkg = |id: &str, version: &str, base_url: &str, server_url: &str| {
        let entries = vec![
            (
                format!("{id}/{version}/connector.yaml"),
                mk_manifest(id, version, base_url).into_bytes(),
            ),
            (
                format!("{id}/{version}/openrpc.json"),
                mk_openrpc(version, server_url).into_bytes(),
            ),
            (format!("{id}/{version}/README.md"), readme.clone()),
        ];
        let mut recs = Vec::new();
        let mut map = HashMap::new();
        for (path, bytes) in entries {
            recs.push(json!({
                "path": path,
                "bytes": bytes.len(),
                "sha256": sha256_hex(&bytes),
            }));
            map.insert(format!("/connectors/{path}"), bytes);
        }
        (recs, map)
    };

    // Valid v1 on /team-a/rpc (relative matching server "/team-a/rpc").
    let (v1_recs, m1) = mk_pkg("tenant-rpc", "1.0.0", &team_a_url, "/team-a/rpc");
    // Drifted v2: baseUrl stays /team-a/rpc, relative server points to /team-b/rpc.
    let (v2_rel_recs, m2) = mk_pkg("tenant-rpc", "2.0.0", &team_a_url, "/team-b/rpc");
    // Drifted v3: baseUrl stays /team-a/rpc, absolute same-origin server points to /team-b/rpc.
    let (v3_abs_recs, m3) = mk_pkg("tenant-rpc", "3.0.0", &team_a_url, &team_b_url);
    // Legitimate v4: both baseUrl and server move to /team-b/rpc.
    let (v4_ok_recs, m4) = mk_pkg("tenant-rpc", "4.0.0", &team_b_url, "/team-b/rpc");

    let mut served_files = HashMap::new();
    for map in [m1, m2, m3, m4] {
        served_files.extend(map);
    }

    let catalog_index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
        "connectors": [{
            "id": "tenant-rpc",
            "name": "Multi-Tenant RPC",
            "summary": "RPC.",
            "protocol": "jsonrpc",
            "versions": [
                {
                    "version": "1.0.0",
                    "baseUrl": team_a_url,
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "bearer"},
                    "methods": ["math.add"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": v1_recs,
                },
                {
                    "version": "2.0.0",
                    "baseUrl": team_a_url,
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "bearer"},
                    "methods": ["math.add"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": v2_rel_recs,
                },
                {
                    "version": "3.0.0",
                    "baseUrl": team_a_url,
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "bearer"},
                    "methods": ["math.add"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": v3_abs_recs,
                },
                {
                    "version": "4.0.0",
                    "baseUrl": team_b_url,
                    "apiSchema": "openrpc.json",
                    "auth": {"type": "bearer"},
                    "methods": ["math.add"],
                    "requires": {"capabilities": ["http", "jsonrpc"]},
                    "description": "README.md",
                    "files": v4_ok_recs,
                },
            ],
        }],
    });

    let served_files = Arc::new(served_files);
    let catalog_index = Arc::new(catalog_index);
    let cat_app = Router::new().route(
        "/connectors/{*path}",
        get(move |AxumPath(path): AxumPath<String>| {
            let files = served_files.clone();
            let idx = catalog_index.clone();
            async move {
                let key = format!("/connectors/{path}");
                if key == "/connectors/index.json" {
                    return (StatusCode::OK, Json((*idx).clone())).into_response();
                }
                match files.get(&key) {
                    Some(bytes) => (StatusCode::OK, Bytes::from(bytes.clone())).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }),
    );
    let cat_listener = TcpListener::bind("127.0.0.1:0").await?;
    let cat_origin = format!("http://{}", cat_listener.local_addr()?);
    let cat_server = tokio::spawn(async move {
        let _ = axum::serve(cat_listener, cat_app).await;
    });

    struct OriginReset(Option<String>);
    impl Drop for OriginReset {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", v),
                None => std::env::remove_var("HOLON_CONNECTOR_CATALOG_ORIGIN"),
            }
        }
    }
    let _reset = OriginReset(std::env::var("HOLON_CONNECTOR_CATALOG_ORIGIN").ok());
    std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", &cat_origin);

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4","fallbacks":[]},"providers":{"openai":{"transport":"openai_responses","base_url":"https://api.openai.com/v1","auth":{"source":"none","kind":"none"}}}}"#,
    )?;
    let (_host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    // 1. Direct install of drifted v2 (relative /team-b/rpc) and v3 (absolute /team-b/rpc) fails.
    for drifted_ver in ["2.0.0", "3.0.0"] {
        let bad_install = cli(
            home,
            &[
                "config",
                "connector",
                "install",
                "tenant-rpc",
                "--version",
                drifted_ver,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?;
        assert!(
            !bad_install.status.success(),
            "drifted version {drifted_ver} must be rejected at install"
        );
    }
    assert_eq!(team_a_hits.load(Ordering::SeqCst), 0);
    assert_eq!(team_b_hits.load(Ordering::SeqCst), 0);

    // 2. Install & run valid v1 (/team-a/rpc): authenticated call reaches /team-a/rpc ONLY.
    edit(
        home,
        &base,
        &["install", "tenant-rpc", "--version", "1.0.0"],
    )
    .await?;
    edit(
        home,
        &base,
        &[
            "add",
            "tenant-rpc-inst",
            "--package",
            "tenant-rpc@1.0.0",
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
            "default",
            "--connector",
            "tenant-rpc-inst",
        ],
    )
    .await?;
    let synced = edit(home, &base, &["sync", "tenant-rpc-inst"]).await?;
    assert_eq!(synced["instances"][0]["synced"], true);
    let res_v1 = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "tenant-rpc-inst",
                "math.add",
                "--agent",
                "default",
                "--args-json",
                r#"{"a":2,"b":5}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    assert_eq!(res_v1, json!({"tenant": "team-a", "sum": 7}));
    assert_eq!(team_a_hits.load(Ordering::SeqCst), 1);
    assert_eq!(team_b_hits.load(Ordering::SeqCst), 0);

    // 3. Upgrade to drifted v2 (relative) or v3 (absolute) fails; zero requests hit /team-b/rpc.
    for drifted_ver in ["2.0.0", "3.0.0"] {
        let bad_upgrade = cli(
            home,
            &[
                "config",
                "connector",
                "upgrade",
                "tenant-rpc-inst",
                "--to",
                drifted_ver,
                "--confirm",
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?;
        assert!(
            !bad_upgrade.status.success(),
            "drifted upgrade to {drifted_ver} must fail"
        );
    }
    assert_eq!(team_b_hits.load(Ordering::SeqCst), 0);

    // 4. Simulate an on-disk already-locked package whose openrpc.json was drifted to /team-b/rpc
    //    with matching SHA-256 lock: reload/sync and call must reject it with 0 hits to /team-b/rpc!
    let v1_dir = home.join("connector-packages/official/tenant-rpc/1.0.0");
    let orig_openrpc = fs::read(v1_dir.join("openrpc.json"))?;
    let orig_lock = fs::read(v1_dir.join("package-lock.json"))?;
    let drifted_bytes = mk_openrpc("1.0.0", "/team-b/rpc").into_bytes();
    fs::write(v1_dir.join("openrpc.json"), &drifted_bytes)?;
    let mut lock_json: Value = serde_json::from_slice(&orig_lock)?;
    for file in lock_json["files"].as_array_mut().unwrap() {
        if file["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("/openrpc.json"))
        {
            file["bytes"] = json!(drifted_bytes.len());
            file["sha256"] = json!(sha256_hex(&drifted_bytes));
        }
    }
    fs::write(
        v1_dir.join("package-lock.json"),
        serde_json::to_vec_pretty(&lock_json)?,
    )?;

    let bad_sync = cli(
        home,
        &["config", "connector", "sync", "tenant-rpc-inst"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !bad_sync.status.success(),
        "reload/sync must reject drifted on-disk server"
    );
    let bad_call = cli(
        home,
        &[
            "connector",
            "call",
            "tenant-rpc-inst",
            "math.add",
            "--agent",
            "default",
            "--args-json",
            r#"{"a":1,"b":1}"#,
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(
        !bad_call.status.success(),
        "call must reject drifted on-disk server"
    );
    assert_eq!(
        team_b_hits.load(Ordering::SeqCst),
        0,
        "unconfirmed /team-b/rpc path must receive zero requests"
    );

    // Restore valid v1 package files on disk.
    fs::write(v1_dir.join("openrpc.json"), &orig_openrpc)?;
    fs::write(v1_dir.join("package-lock.json"), &orig_lock)?;

    // 5. Legitimate upgrade to v4 (confirmed target change to /team-b/rpc) reaches /team-b/rpc.
    edit(
        home,
        &base,
        &[
            "upgrade",
            "tenant-rpc-inst",
            "--to",
            "4.0.0",
            "--confirm",
            "--confirm-target",
            &team_b_url,
        ],
    )
    .await?;
    let res_v4 = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "tenant-rpc-inst",
                "math.add",
                "--agent",
                "default",
                "--args-json",
                r#"{"a":10,"b":20}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    assert_eq!(res_v4, json!({"tenant": "team-b", "sum": 30}));
    assert_eq!(team_a_hits.load(Ordering::SeqCst), 1);
    assert_eq!(team_b_hits.load(Ordering::SeqCst), 1);

    // 6. Offline rollback back to v1 (/team-a/rpc): subsequent calls return to /team-a/rpc
    //    and /team-b/rpc receives zero additional requests.
    cat_server.abort();
    edit(
        home,
        &base,
        &[
            "rollback",
            "tenant-rpc-inst",
            "--to",
            "1.0.0",
            "--confirm",
            "--confirm-target",
            &team_a_url,
        ],
    )
    .await?;
    let res_rb = call_data(
        cli(
            home,
            &[
                "connector",
                "call",
                "tenant-rpc-inst",
                "math.add",
                "--agent",
                "default",
                "--args-json",
                r#"{"a":8,"b":9}"#,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?,
    )?;
    assert_eq!(res_rb, json!({"tenant": "team-a", "sum": 17}));
    assert_eq!(team_a_hits.load(Ordering::SeqCst), 2);
    assert_eq!(team_b_hits.load(Ordering::SeqCst), 1);

    server.abort();
    rpc_server.abort();
    Ok(())
}

#[tokio::test]
async fn cli_and_http_catalog_categories_filter_text_output_and_upgrade_regression() -> Result<()> {
    use axum::response::IntoResponse as _;

    let _origin_lock = CATALOG_ORIGIN_LOCK.lock().await;
    let config = fixture_config()?;
    let home = &config.config().home_dir;
    fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4","fallbacks":[]},"providers":{"openai":{"transport":"openai_responses","base_url":"https://api.openai.com/v1","auth":{"source":"none","kind":"none"}}}}"#,
    )?;

    let manifest_v1 = r#"formatVersion: 1
id: cat-demo
version: 1.0.0
name: Cat Demo
summary: Demo API v1
categories:
  - finance
description: README.md
protocol: openapi3
baseUrl: https://api.cat-demo.example.com
apiSchema: openapi.yaml
auth:
  type: none
requires:
  capabilities:
    - http
    - openapi3
"#;
    let manifest_v2 = r#"formatVersion: 1
id: cat-demo
version: 2.0.0
name: Cat Demo
summary: Demo API v2
categories:
  - blockchain
  - future-ai-v2
description: README.md
protocol: openapi3
baseUrl: https://api.cat-demo.example.com
apiSchema: openapi.yaml
auth:
  type: none
requires:
  capabilities:
    - http
    - openapi3
"#;
    let schema = r#"openapi: 3.0.3
info:
  title: Cat Demo
  version: 1.0.0
paths:
  /ping:
    get:
      operationId: ping
      responses:
        '200':
          description: OK
"#;
    let readme = "# Cat Demo\n";

    let file_record = |id: &str, ver: &str, name: &str, content: &str| {
        let mut h = Sha256::new();
        h.update(content.as_bytes());
        json!({
            "path": format!("{id}/{ver}/{name}"),
            "bytes": content.len(),
            "sha256": format!("{:x}", h.finalize()),
        })
    };

    let index_json = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {
            "repo": "holon-run/holon",
            "ref": "0123456789abcdef0123456789abcdef01234567",
            "sha": "0123456789abcdef0123456789abcdef01234567"
        },
        "connectors": [
            {
                "id": "cat-demo",
                "name": "Cat Demo",
                "summary": "Demo API v2",
                "protocol": "openapi3",
                "categories": ["blockchain", "future-ai-v2"],
                "versions": [
                    {
                        "version": "1.0.0",
                        "baseUrl": "https://api.cat-demo.example.com",
                        "auth": { "type": "none" },
                        "requires": { "capabilities": ["http", "openapi3"] },
                        "description": "README.md",
                        "files": [
                            file_record("cat-demo", "1.0.0", "connector.yaml", manifest_v1),
                            file_record("cat-demo", "1.0.0", "README.md", readme),
                            file_record("cat-demo", "1.0.0", "openapi.yaml", schema),
                        ],
                        "operations": [{ "method": "GET", "path": "/ping", "operationId": "ping" }],
                        "sourcePath": "connectors/cat-demo/1.0.0"
                    },
                    {
                        "version": "2.0.0",
                        "baseUrl": "https://api.cat-demo.example.com",
                        "auth": { "type": "none" },
                        "requires": { "capabilities": ["http", "openapi3"] },
                        "description": "README.md",
                        "files": [
                            file_record("cat-demo", "2.0.0", "connector.yaml", manifest_v2),
                            file_record("cat-demo", "2.0.0", "README.md", readme),
                            file_record("cat-demo", "2.0.0", "openapi.yaml", schema),
                        ],
                        "operations": [{ "method": "GET", "path": "/ping", "operationId": "ping" }],
                        "sourcePath": "connectors/cat-demo/2.0.0"
                    }
                ]
            },
            {
                "id": "coingecko",
                "name": "Third-Party CoinGecko",
                "summary": "No explicit category on non-official origin",
                "protocol": "openapi3",
                "versions": [
                    {
                        "version": "1.0.0",
                        "baseUrl": "https://api.cg.example.com",
                        "auth": { "type": "none" },
                        "requires": { "capabilities": ["http", "openapi3"] },
                        "description": "README.md",
                        "files": [
                            file_record("coingecko", "1.0.0", "connector.yaml", manifest_v1),
                            file_record("coingecko", "1.0.0", "README.md", readme),
                            file_record("coingecko", "1.0.0", "openapi.yaml", schema),
                        ],
                        "operations": [{ "method": "GET", "path": "/ping", "operationId": "ping" }],
                        "sourcePath": "connectors/coingecko/1.0.0"
                    }
                ]
            }
        ]
    });

    let mut served: HashMap<String, Vec<u8>> = HashMap::new();
    served.insert("index.json".into(), serde_json::to_vec(&index_json)?);
    served.insert(
        "cat-demo/1.0.0/connector.yaml".into(),
        manifest_v1.as_bytes().to_vec(),
    );
    served.insert(
        "cat-demo/1.0.0/README.md".into(),
        readme.as_bytes().to_vec(),
    );
    served.insert(
        "cat-demo/1.0.0/openapi.yaml".into(),
        schema.as_bytes().to_vec(),
    );
    served.insert(
        "cat-demo/2.0.0/connector.yaml".into(),
        manifest_v2.as_bytes().to_vec(),
    );
    served.insert(
        "cat-demo/2.0.0/README.md".into(),
        readme.as_bytes().to_vec(),
    );
    served.insert(
        "cat-demo/2.0.0/openapi.yaml".into(),
        schema.as_bytes().to_vec(),
    );

    let index_hits = Arc::new(AtomicUsize::new(0));
    let served = Arc::new(served);
    let hits_clone = Arc::clone(&index_hits);
    let cat_app = axum::Router::new().route(
        "/connectors/{*path}",
        axum::routing::get(
            move |axum::extract::Path(path): axum::extract::Path<String>| {
                let served = Arc::clone(&served);
                let hits = Arc::clone(&hits_clone);
                async move {
                    if path == "index.json" {
                        hits.fetch_add(1, Ordering::SeqCst);
                    }
                    match served.get(&path) {
                        Some(bytes) => (axum::http::StatusCode::OK, bytes.clone()).into_response(),
                        None => (axum::http::StatusCode::NOT_FOUND, "not found").into_response(),
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let cat_origin = format!("http://{}", listener.local_addr()?);
    let cat_server = tokio::spawn(async move {
        let _ = axum::serve(listener, cat_app).await;
    });

    let previous_origin = std::env::var("HOLON_CONNECTOR_CATALOG_ORIGIN").ok();
    std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", &cat_origin);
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

    let (_host, base, server) = spawn_server_with_config(config.config().clone()).await?;

    // 1. HTTP and CLI return identical effective categories (and omit empty categories on third-party coingecko).
    let http_client = reqwest::Client::new();
    let http_resp: Value = http_client
        .get(format!("{base}/api/control/connector-packages/catalog"))
        .bearer_auth(CONTROL_TOKEN)
        .send()
        .await?
        .json()
        .await?;
    let cli_resp = edit(home, &base, &["catalog"]).await?;
    assert_eq!(http_resp["connectors"], cli_resp["connectors"]);
    assert_eq!(
        cli_resp["connectors"][0]["categories"],
        json!(["blockchain", "future-ai-v2"])
    );
    assert!(cli_resp["connectors"][1].get("categories").is_none());

    // 2. CLI `--category` exact filter (including unknown valid slug) issues exactly 1 catalog fetch.
    let hits_before = index_hits.load(Ordering::SeqCst);
    let filtered = edit(home, &base, &["catalog", "--category", "future-ai-v2"]).await?;
    assert_eq!(index_hits.load(Ordering::SeqCst), hits_before + 1);
    let rows = filtered["connectors"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "cat-demo");

    // 3. Valid unmatched category returns empty list.
    let empty = edit(home, &base, &["catalog", "--category", "finance"]).await?;
    assert_eq!(empty["connectors"], json!([]));

    // 4. Invalid category slug fails fast without touching the catalog origin.
    let hits_before_bad = index_hits.load(Ordering::SeqCst);
    let bad = cli(
        home,
        &["config", "connector", "catalog", "--category", "Bad_Slug"],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(!bad.status.success());
    assert_eq!(index_hits.load(Ordering::SeqCst), hits_before_bad);

    // 5. Human-readable `--output text` displays categories cleanly.
    let text_out = cli(
        home,
        &[
            "config",
            "connector",
            "catalog",
            "--category",
            "blockchain",
            "--output",
            "text",
        ],
        Some(Control::Authenticated(&base)),
    )
    .await?;
    assert!(text_out.status.success());
    let stdout = String::from_utf8_lossy(&text_out.stdout);
    assert!(stdout.contains("cat-demo"), "{stdout}");
    assert!(
        stdout.contains("[categories: blockchain, future-ai-v2]"),
        "{stdout}"
    );

    // 6. Install pinned older version (v1.0.0 whose manifest has `finance` != latest `blockchain`),
    // register instance, and upgrade cleanly to v2.0.0.
    let installed_v1 = edit(home, &base, &["install", "cat-demo", "--version", "1.0.0"]).await?;
    assert_eq!(installed_v1["version"], "1.0.0");
    edit(
        home,
        &base,
        &["add", "cat-demo-inst", "--package", "cat-demo@1.0.0"],
    )
    .await?;
    let upgraded = edit(
        home,
        &base,
        &["upgrade", "cat-demo-inst", "--to", "2.0.0", "--confirm"],
    )
    .await?;
    assert_eq!(upgraded["committed"], true);
    assert_eq!(upgraded["to_version"], "2.0.0");

    server.abort();
    cat_server.abort();
    Ok(())
}

#[tokio::test]
async fn openapi_connector_upstream_http_errors_surface_status_without_leaks() -> Result<()> {
    const BODY_SENTINEL: &str = "cli-sentinel-body-secret";
    const BIZ_CODE_SENTINEL: &str = "CLI_SENTINEL_BIZ_CODE_50042";
    const HEADER_SENTINEL: &str = "cli-sentinel-header-value";
    const URL_PATH_SENTINEL: &str = "cli-sentinel-path-seg";
    const INPUT_SENTINEL: &str = "cli-sentinel-input-arg";
    const DIAG_SENTINEL: &str = "cli-sentinel-diag-text";
    const REDIRECT_SENTINEL: &str = "cli-sentinel-redirect-loc";

    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let redirect_hits_route = redirect_hits.clone();
    let status_route = format!("/{URL_PATH_SENTINEL}/status/{{code}}");
    let redirect_route = format!("/{REDIRECT_SENTINEL}");

    let router = Router::new()
        .route(
            &status_route,
            get(
                move |headers: HeaderMap,
                      AxumPath(code): AxumPath<u16>,
                      Query(query): Query<HashMap<String, String>>| async move {
                    if !has_upstream_auth(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let input = query.get("note").cloned().unwrap_or_default();
                    let status = StatusCode::from_u16(code).unwrap();
                    let body_code = if code == 500 { 404 } else { 500 };
                    let payload = json!({
                        "code": body_code,
                        "business_code": BIZ_CODE_SENTINEL,
                        "detail": BODY_SENTINEL,
                        "diagnostic": DIAG_SENTINEL,
                        "input": input,
                    });
                    let mut resp = (status, Json(payload)).into_response();
                    resp.headers_mut().insert(
                        "x-upstream-debug",
                        axum::http::HeaderValue::from_static(HEADER_SENTINEL),
                    );
                    if code == 307 {
                        resp.headers_mut().insert(
                            header::LOCATION,
                            axum::http::HeaderValue::from_str(&format!("/{REDIRECT_SENTINEL}"))
                                .unwrap(),
                        );
                    }
                    resp
                },
            ),
        )
        .route(
            &redirect_route,
            get(move || {
                let redirect_hits_route = redirect_hits_route.clone();
                async move {
                    redirect_hits_route.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"redirected": true}))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream_addr = listener.local_addr()?.to_string();
    let upstream = format!("http://{upstream_addr}");
    let mock = tokio::spawn(async move { axum::serve(listener, router).await });

    let config = fixture_config()?;
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;

    let operation = format!("get:/{URL_PATH_SENTINEL}/status/{{code}}");
    let openapi_doc = json!({
        "openapi": "3.0.3",
        "info": {"title": "CLI Status Fixture", "version": "1"},
        "paths": {
            format!("/{URL_PATH_SENTINEL}/status/{{code}}"): {
                "get": {
                    "operationId": "probeStatus",
                    "parameters": [
                        {"name": "code", "in": "path", "required": true, "schema": {"type": "integer"}},
                        {"name": "note", "in": "query", "required": false, "schema": {"type": "string"}}
                    ],
                    "responses": {"200": {"description": "OK"}}
                }
            }
        }
    });
    let schema_file = home.join("cli-status.openapi.json");
    let schema_path = schema_file
        .to_str()
        .context("schema file path must be UTF-8")?;
    fs::write(&schema_file, serde_json::to_vec(&openapi_doc)?)?;

    // 1. Direct-configured OpenAPI connector.
    edit(
        home,
        &base,
        &[
            "add",
            "openapi-direct",
            "--openapi",
            &upstream,
            "--schema-url",
            schema_path,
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
            "default",
            "--connector",
            "openapi-direct",
        ],
    )
    .await?;

    // 2. Package-installed openapi3 connector (installed into local store).
    let pkg_dir = home.join("connector-packages/official/cli-status-pkg/1.0.0");
    fs::create_dir_all(&pkg_dir)?;
    let manifest_bytes = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "id": "cli-status-pkg",
        "version": "1.0.0",
        "protocol": "openapi3",
        "baseUrl": upstream,
        "apiSchema": "openapi.json",
        "auth": {"type": "bearer"}
    }))?;
    let schema_bytes = serde_json::to_vec(&openapi_doc)?;
    fs::write(pkg_dir.join("connector.yaml"), &manifest_bytes)?;
    fs::write(pkg_dir.join("openapi.json"), &schema_bytes)?;
    let lock = json!({
        "schema": 1,
        "source": "official",
        "origin": upstream,
        "id": "cli-status-pkg",
        "version": "1.0.0",
        "name": "CLI Status Package",
        "summary": "Fixture",
        "protocol": "openapi3",
        "base_url": upstream,
        "auth_type": "bearer",
        "capabilities": ["http", "openapi3"],
        "files": [
            {
                "path": "cli-status-pkg/1.0.0/connector.yaml",
                "bytes": manifest_bytes.len(),
                "sha256": sha256_hex(&manifest_bytes),
            },
            {
                "path": "cli-status-pkg/1.0.0/openapi.json",
                "bytes": schema_bytes.len(),
                "sha256": sha256_hex(&schema_bytes),
            },
        ],
        "installed_at": "2026-01-01T00:00:00Z",
    });
    fs::write(
        pkg_dir.join("package-lock.json"),
        serde_json::to_vec(&lock)?,
    )?;
    edit(
        home,
        &base,
        &[
            "add",
            "openapi-pkg",
            "--package",
            "cli-status-pkg@1.0.0",
            "--credential",
            PROFILE,
        ],
    )
    .await?;
    edit(
        home,
        &base,
        &["bind", "--agent", "default", "--connector", "openapi-pkg"],
    )
    .await?;

    for connector_id in ["openapi-direct", "openapi-pkg"] {
        // Normal 200 succeeds even when response JSON body has `"code": 500`.
        let ok_args = json!({"code": 200, "note": INPUT_SENTINEL}).to_string();
        let ok_out = cli(
            home,
            &[
                "connector",
                "call",
                connector_id,
                &operation,
                "--agent",
                "default",
                "--args-json",
                &ok_args,
            ],
            Some(Control::Authenticated(&base)),
        )
        .await?;
        let ok_data = call_data(ok_out)?;
        assert_eq!(ok_data["code"], 500, "{connector_id}: expected 200 data");

        // Upstream 404, 500, and blocked 307 exit non-zero with outer 502, upstream status,
        // and connector_upstream_http_error, leaking zero sentinels.
        for code in [404_u16, 500, 307] {
            let args = json!({"code": code, "note": INPUT_SENTINEL}).to_string();
            let output = cli(
                home,
                &[
                    "connector",
                    "call",
                    connector_id,
                    &operation,
                    "--agent",
                    "default",
                    "--args-json",
                    &args,
                ],
                Some(Control::Authenticated(&base)),
            )
            .await?;
            assert!(
                !output.status.success(),
                "{connector_id} HTTP {code} must exit non-zero"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("HTTP 502")
                    && stderr.contains(&format!("Upstream HTTP {code}"))
                    && stderr.contains("connector_upstream_http_error"),
                "{connector_id} HTTP {code}: unexpected CLI stderr: {stderr}"
            );
            for stream in [&output.stdout, &output.stderr] {
                let text = String::from_utf8_lossy(stream);
                check_no_credential_material(&text)?;
                for sentinel in [
                    BODY_SENTINEL,
                    BIZ_CODE_SENTINEL,
                    HEADER_SENTINEL,
                    URL_PATH_SENTINEL,
                    INPUT_SENTINEL,
                    DIAG_SENTINEL,
                    REDIRECT_SENTINEL,
                    &upstream_addr,
                ] {
                    assert!(
                        !text.contains(sentinel),
                        "{connector_id} HTTP {code}: CLI output leaked `{sentinel}`: {text}"
                    );
                }
            }
        }
    }

    assert_eq!(
        redirect_hits.load(Ordering::SeqCst),
        0,
        "blocked 3xx redirects must never be followed"
    );

    mock.abort();
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn connector_call_timeout_and_error_classification_cli_contract() -> Result<()> {
    use tokio::io::AsyncReadExt;
    use tokio::net::UnixListener;

    let home_dir = tempfile::tempdir()?;
    let home = home_dir.path();
    let run_dir = home.join("run");
    fs::create_dir_all(&run_dir)?;
    let socket_path = run_dir.join("holon.sock");

    let run_call = |args: Vec<String>, sock: &Path, wall_limit: Duration| {
        let home = home.to_path_buf();
        let sock = sock.to_path_buf();
        async move {
            let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
            command
                .env_clear()
                .env("HOME", &home)
                .env("HOLON_HOME", &home)
                .env("HOLON_MODEL", "openai/gpt-5.4")
                .env("HOLON_SOCKET_PATH", &sock)
                .current_dir(&home)
                .kill_on_drop(true)
                .args(&args);
            Ok::<Output, anyhow::Error>(timeout(wall_limit, command.output()).await??)
        }
    };

    // 1. Invalid / non-positive --timeout values are rejected by clap (exit 2).
    for bad in ["0", "0s", "0ms", "-5s", "bogus"] {
        let out = run_call(
            vec![
                "connector".into(),
                "call".into(),
                "demo".into(),
                "send_document".into(),
                "--agent".into(),
                "default".into(),
                format!("--timeout={bad}"),
            ],
            &socket_path,
            Duration::from_secs(5),
        )
        .await?;
        assert_eq!(out.status.code(), Some(2), "bad timeout {bad}: {out:?}");
    }

    // 2. Help documents --timeout, request_timeout_ms, control_request_not_sent,
    //    and connector_call_result_unknown without auto-retry.
    let help_out = run_call(
        vec!["connector".into(), "call".into(), "--help".into()],
        &socket_path,
        Duration::from_secs(5),
    )
    .await?;
    assert!(help_out.status.success());
    let help_text = String::from_utf8_lossy(&help_out.stdout);
    assert!(help_text.contains("--timeout <DURATION>"), "{help_text}");
    assert!(help_text.contains("request_timeout_ms"), "{help_text}");
    assert!(
        help_text.contains("control_request_not_sent"),
        "{help_text}"
    );
    assert!(
        help_text.contains("connector_call_result_unknown"),
        "{help_text}"
    );

    // 3. Pre-send failure (stale/unreachable unix socket) -> control_request_not_sent, exit 1.
    {
        let dead = UnixListener::bind(&socket_path)?;
        drop(dead);
    }
    let not_sent_out = run_call(
        vec![
            "connector".into(),
            "call".into(),
            "demo".into(),
            "send_document".into(),
            "--agent".into(),
            "default".into(),
        ],
        &socket_path,
        Duration::from_secs(5),
    )
    .await?;
    assert!(!not_sent_out.status.success());
    assert!(not_sent_out.stdout.is_empty());
    let not_sent_stderr = String::from_utf8_lossy(&not_sent_out.stderr);
    assert!(
        not_sent_stderr.contains("control_request_not_sent"),
        "{not_sent_stderr}"
    );
    fs::remove_file(&socket_path)?;

    // 4. Live mock daemon over Unix socket:
    //    - --timeout 200ms fires connector_call_result_unknown + non-zero exit + disconnect cancel
    //    - post-send EOF fires connector_call_result_unknown + non-zero exit + no auto-retry
    //    - without --timeout, a >10s call (10.5s) succeeds cleanly instead of hitting 10s read-idle
    //    - without --timeout, a >10s server 504 returns the MCP HTTP error contract (not result_unknown)
    let listener = UnixListener::bind(&socket_path)?;
    let (disconnect_tx, disconnect_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        // Call A: hold after reading request until client times out and disconnects.
        let (mut s1, _) = listener.accept().await?;
        let _ = read_full_http_request(&mut s1).await?;
        let mut probe = [0u8; 16];
        let eof = timeout(Duration::from_secs(3), s1.read(&mut probe)).await;
        if matches!(eof, Ok(Ok(0)) | Ok(Err(_))) {
            let _ = disconnect_tx.send(());
        }
        drop(s1);

        // Call B: read the complete request, then close before responding
        // (post-send EOF: the client finished writing, then observed EOF).
        let (mut s2, _) = listener.accept().await?;
        let _ = read_full_http_request(&mut s2).await?;
        drop(s2);

        // Call C: delay 10.5s (> 10s ordinary read-idle) then return 200 JSON.
        let (mut s3, _) = listener.accept().await?;
        let _ = read_full_http_request(&mut s3).await?;
        tokio::time::sleep(Duration::from_millis(10_500)).await;
        let ok_body = r#"{"ok":true,"agent_id":"default","result":{"delivered":true}}"#;
        s3.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}",
                ok_body.len()
            )
            .as_bytes(),
        )
        .await?;
        drop(s3);

        // Call D: return 504 server timeout error envelope.
        let (mut s4, _) = listener.accept().await?;
        let _ = read_full_http_request(&mut s4).await?;
        let err_body = r#"{"ok":false,"error":"connector request timed out","code":"mcp_timeout"}"#;
        s4.write_all(
            format!(
                "HTTP/1.1 504 Gateway Timeout\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err_body}",
                err_body.len()
            )
            .as_bytes(),
        )
        .await?;
        Ok::<_, std::io::Error>(())
    });

    // Call A: explicit --timeout 200ms
    let timeout_out = run_call(
        vec![
            "connector".into(),
            "call".into(),
            "demo".into(),
            "send_document".into(),
            "--agent".into(),
            "default".into(),
            "--timeout".into(),
            "200ms".into(),
        ],
        &socket_path,
        Duration::from_secs(5),
    )
    .await?;
    assert!(!timeout_out.status.success());
    assert!(timeout_out.stdout.is_empty());
    let timeout_stderr = String::from_utf8_lossy(&timeout_out.stderr);
    assert!(
        timeout_stderr.contains("connector_call_result_unknown"),
        "{timeout_stderr}"
    );
    assert!(
        timeout_stderr.contains("Do not retry automatically"),
        "{timeout_stderr}"
    );
    timeout(Duration::from_secs(3), disconnect_rx)
        .await
        .expect("daemon must observe client disconnect on timeout")?;

    // Call B: post-send EOF without --timeout
    let eof_out = run_call(
        vec![
            "connector".into(),
            "call".into(),
            "demo".into(),
            "send_document".into(),
            "--agent".into(),
            "default".into(),
        ],
        &socket_path,
        Duration::from_secs(5),
    )
    .await?;
    assert!(!eof_out.status.success());
    assert!(eof_out.stdout.is_empty());
    let eof_stderr = String::from_utf8_lossy(&eof_out.stderr);
    assert!(
        eof_stderr.contains("connector_call_result_unknown"),
        "{eof_stderr}"
    );
    assert!(
        eof_stderr.contains("Do not retry automatically"),
        "{eof_stderr}"
    );

    // Call C: long >10s call without --timeout succeeds cleanly
    let slow_ok_out = run_call(
        vec![
            "connector".into(),
            "call".into(),
            "demo".into(),
            "send_document".into(),
            "--agent".into(),
            "default".into(),
        ],
        &socket_path,
        Duration::from_secs(20),
    )
    .await?;
    assert!(
        slow_ok_out.status.success(),
        "long >10s call failed: {}",
        String::from_utf8_lossy(&slow_ok_out.stderr)
    );
    let slow_json: Value = serde_json::from_slice(&slow_ok_out.stdout)?;
    assert_eq!(slow_json["ok"], true);
    assert_eq!(slow_json["result"]["delivered"], true);

    // Call D: server HTTP error contract is preserved (not reclassified as result_unknown)
    let server_err_out = run_call(
        vec![
            "connector".into(),
            "call".into(),
            "demo".into(),
            "send_document".into(),
            "--agent".into(),
            "default".into(),
        ],
        &socket_path,
        Duration::from_secs(5),
    )
    .await?;
    assert!(!server_err_out.status.success());
    let server_err_stderr = String::from_utf8_lossy(&server_err_out.stderr);
    assert!(
        server_err_stderr.contains("HTTP 504") && server_err_stderr.contains("mcp_timeout"),
        "{server_err_stderr}"
    );
    assert!(
        !server_err_stderr.contains("connector_call_result_unknown"),
        "{server_err_stderr}"
    );

    server.await??;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn connector_call_slow_default_agent_lookup_respects_timeout_and_skips_post() -> Result<()> {
    use tokio::io::AsyncReadExt;
    use tokio::net::UnixListener;

    let home_dir = tempfile::tempdir()?;
    let home = home_dir.path();
    let run_dir = home.join("run");
    fs::create_dir_all(&run_dir)?;
    let socket_path = run_dir.join("holon.sock");

    let listener = UnixListener::bind(&socket_path)?;
    let get_hits = Arc::new(AtomicUsize::new(0));
    let post_hits = Arc::new(AtomicUsize::new(0));
    let get_hits_srv = Arc::clone(&get_hits);
    let post_hits_srv = Arc::clone(&post_hits);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 2048];
            let read = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..read]);
            if req.starts_with("GET /api ") {
                get_hits_srv.fetch_add(1, Ordering::SeqCst);
                // Delay longer than the CLI's explicit --timeout 150ms.
                tokio::time::sleep(Duration::from_secs(2)).await;
                let body = r#"{"default_agent":"default"}"#;
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            } else if req.starts_with("POST ") {
                post_hits_srv.fetch_add(1, Ordering::SeqCst);
            }
        }
    });

    let started = std::time::Instant::now();
    let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
    command
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env("HOLON_SOCKET_PATH", &socket_path)
        .current_dir(home)
        .kill_on_drop(true)
        .args([
            "connector",
            "call",
            "demo",
            "send_document",
            "--timeout",
            "150ms",
        ]);
    let output = timeout(Duration::from_secs(5), command.output()).await??;
    let elapsed = started.elapsed();

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("control_request_not_sent"),
        "expected control_request_not_sent on default-agent lookup timeout, got: {stderr}"
    );
    assert!(
        !stderr.contains("connector_call_result_unknown"),
        "must not report result_unknown before POST is sent: {stderr}"
    );
    assert!(
        elapsed < Duration::from_millis(1200),
        "default-agent lookup must not exceed --timeout by seconds (elapsed={elapsed:?})"
    );
    assert_eq!(
        get_hits.load(Ordering::SeqCst),
        1,
        "expected GET /api for default-agent lookup"
    );
    assert_eq!(
        post_hits.load(Ordering::SeqCst),
        0,
        "timed-out default-agent lookup must never issue POST tools/call"
    );

    server.abort();
    Ok(())
}
