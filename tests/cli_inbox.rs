use std::{
    collections::VecDeque,
    net::SocketAddr,
    process::Output,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, Method, StatusCode},
    Json, Router,
};
use clap::{error::ErrorKind, Parser};
use holon::{
    cli::Cli,
    types::{
        HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AGENT_ID_HEADER, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV,
    },
};
use serde_json::{json, Value};
use tokio::{io::AsyncReadExt, net::TcpListener, process::Command, task::JoinHandle};

const CALLER: &str = "fixture-agent";

fn follow_responses(fixture: &Fixture, tool: &str, data: Value) {
    fixture.respond(
        StatusCode::OK,
        json!({"items":[{"connector_id":"chat","granted_events":["chat.messages"]}]}),
    );
    fixture.respond(
        StatusCode::OK,
        json!({"connector_id":"chat","tool_name":tool,"is_error":false,"structured_content":data}),
    );
}

fn chat_feed() -> Value {
    json!({"event_name":"chat.messages","arguments":{"room":"team"},"delivery":"stream","policy":"quiet","retire_on_terminal":false})
}

#[tokio::test]
async fn inbox_follow_catalog_and_preview_do_not_subscribe() {
    let fixture = Fixture::new().await;
    let catalog = json!({"version":1,"templates":[{"name":"room","target":"name"}]});
    follow_responses(&fixture, "follow_list", catalog.clone());
    assert_json_output(
        run(fixture.caller_command(&["follow", "chat", "--list"])).await,
        &catalog,
    );
    follow_responses(
        &fixture,
        "follow_expand",
        json!({"version":1,"subscriptions":[chat_feed()]}),
    );
    fixture.respond(StatusCode::OK, json!({"items":[]}));
    assert_json_output(
        run(fixture.caller_command(&["follow", "chat", "room", "team", "--dry-run"])).await,
        &json!({"ok":true,"agent_id":CALLER,"connector_id":"chat","template":"room","target":"team","dry_run":true,"subscriptions":[{"action":"create","subscription":chat_feed()}]}),
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 5);
    assert_request(
        &requests[3],
        Method::POST,
        &format!("/api/control/agents/{CALLER}/connectors/chat/tools/call"),
        Some(CALLER),
        Some(json!({"tool_name":"follow_expand","arguments":{"template":"room","target":"team"}})),
    );
    assert_eq!(requests[4].method, Method::GET);
}

#[tokio::test]
async fn inbox_follow_rejects_bad_plans_before_any_add() {
    for bad in [
        json!({"connector_id":"elsewhere"}),
        json!({"event_name":"other"}),
        json!({"delivery":"exec"}),
        json!({"arguments":null}),
        json!({}),
    ] {
        let fixture = Fixture::new().await;
        let mut feed = chat_feed();
        feed.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        follow_responses(
            &fixture,
            "follow_expand",
            json!({"version":1,"subscriptions":[chat_feed(),feed]}),
        );
        let output = run(fixture.caller_command(&["follow", "chat", "room", "team"])).await;
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(fixture.requests().len(), 2);
    }
}

#[tokio::test]
async fn inbox_follow_applies_plugin_arguments_to_selected_connector() {
    let fixture = Fixture::new().await;
    follow_responses(
        &fixture,
        "follow_expand",
        json!({"version":1,"subscriptions":[chat_feed()]}),
    );
    fixture.respond(StatusCode::OK, json!({"items":[]}));
    fixture.respond(
        StatusCode::OK,
        json!({"binding_id":"b","created":true,"status":"active"}),
    );
    let output = run(fixture.caller_command(&["follow", "chat", "room", "team"])).await;
    assert!(output.status.success());
    let mut body = chat_feed();
    body["connector_id"] = json!("chat");
    assert_request(
        &fixture.requests()[3],
        Method::POST,
        &format!("{BASE}/subscriptions"),
        Some(CALLER),
        Some(body),
    );
}
const BASE: &str = "/api/control/agents/fixture-agent/inbox";

#[derive(Debug)]
struct RecordedRequest {
    method: Method,
    path: String,
    caller_headers: Vec<String>,
    authorization: Option<String>,
    body: Option<Value>,
}

#[derive(Default)]
struct MockState {
    requests: Vec<RecordedRequest>,
    responses: VecDeque<(StatusCode, Value)>,
}

async fn mock_control(
    State(state): State<Arc<Mutex<MockState>>>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, 16_384).await.unwrap();
    let path = parts.uri.path_and_query().unwrap().to_string();
    let caller_headers = parts
        .headers
        .get_all(HOLON_CALLER_AGENT_ID_HEADER)
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect();
    let authorization = parts
        .headers
        .get(header::AUTHORIZATION)
        .map(|value| value.to_str().unwrap().to_owned());
    let body = (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).unwrap());
    let mut state = state.lock().unwrap();
    state.requests.push(RecordedRequest {
        method: parts.method,
        path,
        caller_headers,
        authorization,
        body,
    });
    let (status, response) = state.responses.pop_front().unwrap_or_else(|| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "unexpected mock control request"}),
        )
    });
    (status, Json(response))
}

struct Fixture {
    addr: SocketAddr,
    home: tempfile::TempDir,
    state: Arc<Mutex<MockState>>,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MockState::default()));
        let app = Router::new()
            .route(
                "/api/auth/method",
                axum::routing::get(|| async { Json(json!({"mode": "local"})) }),
            )
            .route(
                "/api/handshake",
                axum::routing::get(|| async { Json(json!({})) }),
            )
            .fallback(mock_control)
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            addr,
            home: tempfile::tempdir().unwrap(),
            state,
            server,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        self.inbox_command(&[], args)
    }

    fn inbox_command(&self, global: &[&str], args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
        // Never inherit ambient caller declarations, auth or config.
        command
            .env_clear()
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_HTTP_ADDR", self.addr.to_string())
            .env("HOLON_CONTROL_TOKEN", "fixture-token")
            .env("HOLON_AGENT_ID", "fixture-cli-config")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .current_dir(self.home.path())
            .kill_on_drop(true)
            .args(global)
            .arg("inbox")
            .args(args);
        command
    }

    fn caller_command(&self, args: &[&str]) -> Command {
        let mut command = self.command(args);
        command
            .env(HOLON_CALLER_AGENT_ID_ENV, CALLER)
            .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        command
    }

    fn respond(&self, status: StatusCode, body: Value) {
        self.state
            .lock()
            .unwrap()
            .responses
            .push_back((status, body));
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        std::mem::take(&mut self.state.lock().unwrap().requests)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn run(mut command: Command) -> Output {
    tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .expect("fixture CLI command timed out")
        .expect("run fixture CLI")
}

fn assert_json_output(output: Output, expected: &Value) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{}\n", serde_json::to_string_pretty(expected).unwrap())
    );
}

fn assert_request(
    request: &RecordedRequest,
    method: Method,
    path: &str,
    caller: Option<&str>,
    body: Option<Value>,
) {
    assert_eq!(request.method, method);
    assert_eq!(request.path, path);
    assert_eq!(
        request
            .caller_headers
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        caller.into_iter().collect::<Vec<_>>()
    );
    assert_eq!(
        request.authorization.as_deref(),
        Some("Bearer fixture-token")
    );
    assert_eq!(request.body, body);
}

#[test]
fn inbox_clap_rejects_conflicting_or_missing_modes() {
    for flags in [
        &["--no-ack"][..],
        &["--peek"],
        &["--include-acked"],
        &["--ack-through", "2"],
    ] {
        let mut args = vec!["holon", "inbox", "read", "--ack"];
        args.extend_from_slice(flags);
        assert!(Cli::try_parse_from(args).is_err());
    }
    for flags in [
        &["--binding", "b"][..],
        &["--group", "g"],
        &["--group-by-key"],
        &["--after", "0"],
        &["--ack-through", "0"],
        &["--limit", "1"],
        &["--include-acked"],
        &["--include-payload"],
    ] {
        let mut args = vec!["holon", "inbox", "read", "entry"];
        args.extend_from_slice(flags);
        assert_eq!(
            Cli::try_parse_from(args.iter().copied())
                .unwrap_err()
                .kind(),
            ErrorKind::ArgumentConflict,
            "{args:?}"
        );
    }
    assert_eq!(
        Cli::try_parse_from(["holon", "inbox", "ack", "--id", "entry", "--through", "1"])
            .unwrap_err()
            .kind(),
        ErrorKind::ArgumentConflict
    );
    assert_eq!(
        Cli::try_parse_from(["holon", "inbox", "ack"])
            .unwrap_err()
            .kind(),
        ErrorKind::MissingRequiredArgument
    );
}

#[tokio::test]
async fn operator_status_uses_daemon_default_and_prints_aggregated_status_json() {
    let fixture = Fixture::new().await;
    let status = json!({
        "head_position": 8, "retained_floor_position": 2, "unread_count": 1,
        "unread_bytes": 4, "wake_hold_until": null, "bindings": []
    });
    let connector_items = json!([{
        "connector_id": "github-work",
        "transport": "stdio",
        "has_credential_profile": true,
        "granted_tools": ["*"],
        "granted_events": ["*"],
        "source": "legacy_migrated",
        "access_scope": "direct"
    }]);
    let sub_items = json!([{
        "binding_id": "mcp:sub-1",
        "owner_agent_id": "fixture-default",
        "connector_id": "github-work",
        "event_name": "github.pr.activity",
        "status": "active"
    }]);
    fixture.respond(StatusCode::OK, json!({"default_agent": "fixture-default"}));
    fixture.respond(StatusCode::OK, status);
    fixture.respond(
        StatusCode::OK,
        json!({"ok": true, "agent_id": "fixture-default", "items": connector_items}),
    );
    fixture.respond(
        StatusCode::OK,
        json!({"ok": true, "agent_id": "fixture-default", "items": sub_items}),
    );

    assert_json_output(
        run(fixture.command(&["status"])).await,
        &json!({
            "head_position": 8,
            "retained_floor_position": 2,
            "unread_count": 1,
            "unread_bytes": 4,
            "wake_hold_until": null,
            "bindings": [],
            "connector_access": connector_items,
            "subscriptions": sub_items,
            "summary": {
                "connector_access_count": 1,
                "legacy_migrated_connectors": 1,
                "active_subscriptions": 1,
                "degraded_subscriptions": 0,
                "stopped_subscriptions": 0
            }
        }),
    );

    let requests = fixture.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].method, Method::GET);
    assert_eq!(requests[0].path, "/api");
    assert!(requests[0].caller_headers.is_empty());
    assert_request(
        &requests[1],
        Method::GET,
        "/api/control/agents/fixture-default/inbox/status",
        None,
        None,
    );
    assert_request(
        &requests[2],
        Method::GET,
        "/api/control/agents/fixture-default/connectors",
        None,
        None,
    );
    assert_request(
        &requests[3],
        Method::GET,
        "/api/control/agents/fixture-default/inbox/subscriptions",
        None,
        None,
    );
}

#[tokio::test]
async fn remote_inbox_self_read_and_sub_target_validation() -> anyhow::Result<()> {
    use holon::config::{
        credential_store_path, normalize_profile_origin, profiles_config_path,
        write_credential_profile_at, ConnectionProfileEntry, CredentialKind, CredentialProfileFile,
        ProfilesConfigFile, ProfilesConfigTransaction,
    };
    let fixture = Fixture::new().await;
    let home = fixture.home.path();
    write_credential_profile_at(
        &credential_store_path(home),
        "fixture",
        CredentialProfileFile {
            kind: CredentialKind::BearerToken,
            material: "fixture-token".into(),
            username: None,
            password: None,
            fields: Default::default(),
            headers: Default::default(),
            http_binding: None,
            oauth: None,
        },
    )?;
    let origin = normalize_profile_origin(&format!("http://{}", fixture.addr))?;
    let mut doc = ProfilesConfigFile::default();
    doc.profiles.insert(
        "remote".into(),
        ConnectionProfileEntry::new(&origin, Some("fixture".into()), false)?,
    );
    ProfilesConfigTransaction::begin(&profiles_config_path(home))?.save(&doc)?;
    let remote = |args: &[&str]| {
        let mut cmd = fixture.inbox_command(&["--profile", "remote"], args);
        cmd.env(HOLON_CALLER_AGENT_ID_ENV, CALLER)
            .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        cmd
    };
    for args in [&["read"][..], &["sub", "list"]] {
        let output = run(remote(args)).await;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("--agent"));
    }
    assert!(fixture.requests().is_empty());
    fixture.respond(StatusCode::OK, json!({"acked_count":1}));
    assert_json_output(
        run(remote(&["read", "--agent", CALLER])).await,
        &json!({"acked_count":1}),
    );
    assert_request(
        &fixture.requests()[0],
        Method::POST,
        &format!("{BASE}/entries/read"),
        Some(CALLER),
        Some(json!({"ack":true,"group_by_key":false,"include_acked":false})),
    );
    for args in [
        ["sub", "--agent", CALLER, "list"],
        ["sub", "list", "--agent", CALLER],
    ] {
        fixture.respond(StatusCode::OK, json!({"items":[]}));
        assert_json_output(run(remote(&args)).await, &json!({"items":[]}));
    }
    let requests = fixture.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, requests[1].path);
    Ok(())
}

#[tokio::test]
async fn explicit_target_obeys_ack_flags_regardless_of_declared_caller() {
    let fixture = Fixture::new().await;
    for caller in [None, Some("peer"), Some(CALLER)] {
        for (flag, post) in [
            (None, caller == Some(CALLER)),
            (Some("--ack"), true),
            (Some("--peek"), false),
            (Some("--no-ack"), false),
        ] {
            for detail in [false, true] {
                let mut args = vec!["read", "--agent", CALLER];
                args.extend(flag);
                args.push(if detail { "entry" } else { "--include-payload" });
                let mut command = fixture.command(&args);
                if let Some(agent) = caller {
                    command
                        .env(HOLON_CALLER_AGENT_ID_ENV, agent)
                        .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
                }
                let result = json!({"acked_count": usize::from(post)});
                fixture.respond(StatusCode::OK, result.clone());
                assert_json_output(run(command).await, &result);
                let requests = fixture.requests();
                assert_eq!(requests.len(), 1);
                let suffix = match (detail, post) {
                    (true, true) => "/entry/read",
                    (true, false) => "/entry",
                    (false, true) => "/read",
                    (false, false) => "?include_payload=true",
                };
                let body = post.then(|| if detail {json!({"ack":true})} else {
                    json!({"ack":true,"include_payload":true,"include_acked":false,"group_by_key":false})
                });
                assert_request(
                    &requests[0],
                    if post { Method::POST } else { Method::GET },
                    &format!("{BASE}/entries{suffix}"),
                    caller,
                    body,
                );
            }
        }
    }
}

#[tokio::test]
async fn caller_read_get_encodes_query_and_detail_without_acknowledging() {
    let fixture = Fixture::new().await;
    let first_page = json!({
        "entries": [], "last_position": null, "next_after_position": 0, "has_more": false
    });
    fixture.respond(StatusCode::OK, first_page.clone());
    assert_json_output(
        run(fixture.caller_command(&["read", "--peek"])).await,
        &first_page,
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0],
        Method::GET,
        &format!("{BASE}/entries"),
        Some(CALLER),
        None,
    );

    let page = json!({
        "entries": [], "last_position": null, "next_after_position": 6, "has_more": false
    });
    fixture.respond(StatusCode::OK, page.clone());
    let read = fixture.caller_command(&[
        "read",
        "--after",
        "6",
        "--binding",
        "b/+",
        "--group",
        "a & b",
        "--group-by-key",
        "--include-acked",
        "--limit",
        "2",
    ]);
    assert_json_output(run(read).await, &page);
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0], Method::GET,
        &format!("{BASE}/entries?after_position=6&binding_id=b%2F%2B&group_key=a+%26+b&group_by_key=true&include_acked=true&limit=2"),
        Some(CALLER), None,
    );

    let detail = json!({
        "metadata": {"entry": {"entry_id": "entry/a?", "position": 6}},
        "payload": {
            "content_type": "application/json", "payload_size": 10,
            "payload_sha256": "fixture-digest", "payload_json": {"key": 42}
        }
    });
    fixture.respond(StatusCode::OK, detail.clone());
    let show = fixture.caller_command(&["read", "entry/a?", "--no-ack", "--agent", CALLER]);
    assert_json_output(run(show).await, &detail);
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0],
        Method::GET,
        &format!("{BASE}/entries/entry%2Fa%3F"),
        Some(CALLER),
        None,
    );
}

#[tokio::test]
async fn caller_context_uses_one_read_only_request_with_independent_limits() {
    let fixture = Fixture::new().await;
    let window = json!({
        "anchor_position": 6,
        "scope": "same_conversation",
        "entries": [{"entry": {"position": 6}}, {"entry": {"position": 8}}],
        "before": "more",
        "after": "natural_end",
        "retained_floor_position": 0
    });
    fixture.respond(StatusCode::OK, window.clone());
    let context = fixture.caller_command(&["context", "6", "--before", "0", "--after", "2"]);
    assert_json_output(run(context).await, &window);
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0],
        Method::GET,
        &format!("{BASE}/context?position=6&before=0&after=2"),
        Some(CALLER),
        None,
    );
}

#[tokio::test]
async fn caller_ack_and_atomic_read_use_one_post_and_print_the_envelope() {
    let fixture = Fixture::new().await;
    let page = json!({
        "entries": [], "last_position": null, "next_after_position": 7, "has_more": false
    });
    for (args, body, envelope_page) in [
        (
            &["ack", "--id", "a", "b", "--id", "c"][..],
            json!({"entry_ids": ["a", "b", "c"]}),
            Value::Null,
        ),
        (
            &["ack", "--through", "7"],
            json!({"through_position": 7}),
            Value::Null,
        ),
        (
            &["read", "--ack-through", "7", "--limit", "4"],
            json!({
                "through_position": 7,
                "read_next": {"limit": 4, "group_by_key": false, "include_acked": false}
            }),
            page.clone(),
        ),
        (
            &[
                "read",
                "--ack-through",
                "5",
                "--after",
                "7",
                "--binding",
                "bind",
                "--group",
                "group",
                "--group-by-key",
                "--include-acked",
            ],
            json!({
                "through_position": 5,
                "read_next": {
                    "after_position": 7, "binding_id": "bind", "group_key": "group",
                    "group_by_key": true, "include_acked": true
                }
            }),
            page,
        ),
    ] {
        let response = json!({
            "ok": true, "agent_id": CALLER, "acked_count": 3, "page": envelope_page
        });
        fixture.respond(StatusCode::OK, response.clone());
        assert_json_output(run(fixture.caller_command(args)).await, &response);
        let requests = fixture.requests();
        assert_eq!(requests.len(), 1);
        assert_request(
            &requests[0],
            Method::POST,
            &format!("{BASE}/ack"),
            Some(CALLER),
            Some(body),
        );
    }
}

#[tokio::test]
async fn explicit_other_agent_preserves_provenance_and_surfaces_http_403() {
    let fixture = Fixture::new().await;
    fixture.respond(
        StatusCode::FORBIDDEN,
        json!({"code": "forbidden", "error": "access denied"}),
    );
    let output = run(fixture.caller_command(&["status", "--agent", "fixture-other"])).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("HTTP 403") && error.contains("forbidden"),
        "{error}"
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0],
        Method::GET,
        "/api/control/agents/fixture-other/inbox/status",
        Some(CALLER),
        None,
    );
}

#[tokio::test]
async fn malformed_caller_context_fails_before_any_http_request() {
    let fixture = Fixture::new().await;
    for (env, expected_variable) in [
        (
            &[(HOLON_CALLER_AGENT_ID_ENV, "")][..],
            HOLON_CALLER_AGENT_ID_ENV,
        ),
        (
            &[(HOLON_CALLER_AGENT_ID_ENV, " \t")],
            HOLON_CALLER_AGENT_ID_ENV,
        ),
        (
            &[(HOLON_CALLER_AGENT_ID_ENV, "fixture/bad")],
            HOLON_CALLER_AGENT_ID_ENV,
        ),
        (
            &[(HOLON_CALLER_AGENT_ID_ENV, CALLER)],
            HOLON_CALLER_AUTHORITY_CLASS_ENV,
        ),
        (
            &[(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction")],
            HOLON_CALLER_AGENT_ID_ENV,
        ),
        (
            &[
                (HOLON_CALLER_AGENT_ID_ENV, CALLER),
                (
                    HOLON_CALLER_AUTHORITY_CLASS_ENV,
                    "fixture-invalid-authority",
                ),
            ],
            HOLON_CALLER_AUTHORITY_CLASS_ENV,
        ),
        (
            &[
                (HOLON_CALLER_AGENT_ID_ENV, CALLER),
                (HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction"),
                (HOLON_CALLER_SOURCE_TURN_ID_ENV, ""),
            ],
            HOLON_CALLER_SOURCE_TURN_ID_ENV,
        ),
    ] {
        let mut command = fixture.command(&["status"]);
        command.envs(env.iter().copied());
        let output = run(command).await;
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(expected_variable), "{error}");
        assert!(!error.contains("fixture-invalid-authority"), "{error}");
        assert!(
            fixture.requests().is_empty(),
            "malformed caller reached HTTP"
        );
    }

    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let mut command = fixture.command(&["ack", "--through", "1"]);
        command.env(HOLON_CALLER_AGENT_ID_ENV, OsString::from_vec(vec![0xff]));
        let output = run(command).await;
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8(output.stderr)
            .unwrap()
            .contains(HOLON_CALLER_AGENT_ID_ENV));
        assert!(
            fixture.requests().is_empty(),
            "non-UTF-8 caller reached HTTP"
        );
    }
}

#[tokio::test]
async fn webhook_url_ensures_default_and_prints_response() {
    let fixture = Fixture::new().await;
    let ensured = json!({
        "ok": true, "agent_id": CALLER, "binding_id": "webhook:fixture-agent:default",
        "webhook_name": "default",
        "webhook_url": "http://127.0.0.1:7878/api/inbox/webhooks/iwh-token",
        "status": "active", "generation": 1, "token_fingerprint": "iwh-token12345",
        "rotated": true
    });
    fixture.respond(StatusCode::OK, ensured.clone());
    assert_json_output(
        run(fixture.caller_command(&["webhook", "url"])).await,
        &ensured,
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0],
        Method::POST,
        "/api/control/agents/fixture-agent/inbox/webhooks/ensure",
        Some(CALLER),
        Some(json!({"name": "default"})),
    );
}

#[tokio::test]
async fn webhook_url_passes_name_policy_and_window_options() {
    let fixture = Fixture::new().await;
    fixture.respond(StatusCode::OK, json!({"ok": true}));
    assert_json_output(
        run(fixture.caller_command(&[
            "webhook",
            "url",
            "--name",
            "ci",
            "--policy",
            "quiet",
            "--quiet-window-ms",
            "250",
            "--max-hold-ms",
            "500",
            "--receive-filter",
            r#"{"exclude":{"group_key":["example-noise"]}}"#,
        ]))
        .await,
        &json!({"ok": true}),
    );
    let requests = fixture.requests();
    assert_request(
        &requests[0],
        Method::POST,
        "/api/control/agents/fixture-agent/inbox/webhooks/ensure",
        Some(CALLER),
        Some(json!({
            "name": "ci", "policy": "quiet", "quiet_window_ms": 250, "max_hold_ms": 500,
            "filters": { "receive": { "exclude": { "group_key": ["example-noise"] } } }
        })),
    );
}

#[tokio::test]
async fn webhook_list_rotate_and_revoke_hit_expected_routes() {
    let fixture = Fixture::new().await;
    for expected in [
        (
            Method::GET,
            None,
            json!({"items": [], "callback_base_url_is_loopback": true}),
        ),
        (
            Method::POST,
            Some(json!({"name": "alerts"})),
            json!({"ok": true, "webhook_url": "http://127.0.0.1:7878/api/inbox/webhooks/t"}),
        ),
        (
            Method::POST,
            Some(json!({"name": "default"})),
            json!({"ok": true}),
        ),
    ] {
        fixture.respond(StatusCode::OK, expected.2.clone());
    }
    assert_json_output(
        run(fixture.caller_command(&["webhook", "list"])).await,
        &json!({"items": [], "callback_base_url_is_loopback": true}),
    );
    assert_json_output(
        run(fixture.caller_command(&["webhook", "rotate", "--name", "alerts"])).await,
        &json!({"ok": true, "webhook_url": "http://127.0.0.1:7878/api/inbox/webhooks/t"}),
    );
    assert_json_output(
        run(fixture.caller_command(&["webhook", "revoke"])).await,
        &json!({"ok": true}),
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 3);
    assert_request(
        &requests[0],
        Method::GET,
        "/api/control/agents/fixture-agent/inbox/webhooks",
        Some(CALLER),
        None,
    );
    assert_request(
        &requests[1],
        Method::POST,
        "/api/control/agents/fixture-agent/inbox/webhooks/rotate",
        Some(CALLER),
        Some(json!({"name": "alerts"})),
    );
    assert_request(
        &requests[2],
        Method::POST,
        "/api/control/agents/fixture-agent/inbox/webhooks/revoke",
        Some(CALLER),
        Some(json!({"name": "default"})),
    );
}

#[tokio::test]
async fn inbox_sub_add_list_status_and_remove_hit_expected_routes() {
    let fixture = Fixture::new().await;
    fixture.respond(
        StatusCode::OK,
        json!({"ok": true, "binding_id": "mcp:abc123", "status": "opening", "start_position": 0}),
    );
    fixture.respond(StatusCode::OK, json!({"ok": true, "items": []}));
    fixture.respond(
        StatusCode::OK,
        json!({"ok": true, "subscription": {"binding_id": "mcp:abc123"}}),
    );
    fixture.respond(
        StatusCode::OK,
        json!({"ok": true, "binding_id": "mcp:abc123", "status": "revoked", "generation": 2}),
    );

    assert_json_output(
        run(fixture.caller_command(&[
            "sub",
            "add",
            "github.pr.checks",
            "--installation",
            "github-work",
            "--arg",
            "repo=holon-run/holon",
            "--policy",
            "coalesced",
            "--delivery",
            "poll",
            "--retire-on-terminal",
            "true",
            "--ttl",
            "30m",
            "--receive-filter",
            r#"{"include":{"group_key":["example-release"," padded "]}}"#,
            "--wake-filter",
            r#"{"include":{"event_name":["example.completed"]}}"#,
        ]))
        .await,
        &json!({"ok": true, "binding_id": "mcp:abc123", "status": "opening", "start_position": 0}),
    );
    assert_json_output(
        run(fixture.caller_command(&["sub", "list", "--agent", CALLER])).await,
        &json!({"ok": true, "items": []}),
    );
    assert_json_output(
        run(fixture.caller_command(&["sub", "status", "mcp:abc123"])).await,
        &json!({"ok": true, "subscription": {"binding_id": "mcp:abc123"}}),
    );
    assert_json_output(
        run(fixture.caller_command(&["sub", "remove", "mcp:abc123"])).await,
        &json!({"ok": true, "binding_id": "mcp:abc123", "status": "revoked", "generation": 2}),
    );

    let requests = fixture.requests();
    assert_eq!(requests.len(), 4);
    assert_request(
        &requests[0],
        Method::POST,
        "/api/control/agents/fixture-agent/inbox/subscriptions",
        Some(CALLER),
        Some(json!({
            "event_name": "github.pr.checks",
            "connector_id": "github-work",
            "arguments": { "repo": "holon-run/holon" },
            "policy": "coalesced",
            "delivery": "poll",
            "retire_on_terminal": true,
            "ttl_ms": 1_800_000,
            "filters": {
                "receive": { "include": { "group_key": ["example-release", " padded "] } },
                "wake": { "include": { "event_name": ["example.completed"] } }
            }
        })),
    );
    assert_request(
        &requests[1],
        Method::GET,
        "/api/control/agents/fixture-agent/inbox/subscriptions",
        Some(CALLER),
        None,
    );
    assert_request(
        &requests[2],
        Method::GET,
        "/api/control/agents/fixture-agent/inbox/subscriptions/mcp:abc123",
        Some(CALLER),
        None,
    );
    assert_request(
        &requests[3],
        Method::DELETE,
        "/api/control/agents/fixture-agent/inbox/subscriptions/mcp:abc123",
        Some(CALLER),
        None,
    );
}

#[tokio::test]
async fn inbox_sub_remove_repeats_the_same_bodyless_request() {
    let fixture = Fixture::new().await;
    let revoked =
        json!({"ok": true, "binding_id": "mcp:abc123", "status": "revoked", "generation": 2});
    fixture.respond(StatusCode::OK, revoked.clone());
    fixture.respond(StatusCode::OK, revoked.clone());
    for _ in 0..2 {
        assert_json_output(
            run(fixture.caller_command(&["sub", "remove", "mcp:abc123"])).await,
            &revoked,
        );
    }
    let requests = fixture.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_request(
            request,
            Method::DELETE,
            "/api/control/agents/fixture-agent/inbox/subscriptions/mcp:abc123",
            Some(CALLER),
            None,
        );
    }
}

#[tokio::test]
async fn inbox_sub_remove_reports_an_unconfirmed_outcome_when_the_response_is_lost() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dropper = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 2048];
        let _ = stream.read(&mut request).await;
        // Drop the connection without answering: the revoke may be committed.
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
    // Never inherit ambient caller declarations, auth or config.
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HOLON_HOME", home.path())
        .env("HOLON_HTTP_ADDR", addr.to_string())
        .env("HOLON_CONTROL_TOKEN", "fixture-token")
        .env("HOLON_AGENT_ID", "fixture-cli-config")
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env(HOLON_CALLER_AGENT_ID_ENV, CALLER)
        .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction")
        .current_dir(home.path())
        .kill_on_drop(true)
        .arg("inbox")
        .args(["sub", "remove", "mcp:abc123"]);

    let output = run(command).await;
    dropper.await.unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("outcome is unconfirmed"), "{stderr}");
    assert!(
        stderr.contains("holon inbox sub status mcp:abc123"),
        "{stderr}"
    );
    assert!(stderr.contains("holon inbox sub list"), "{stderr}");
    assert!(!stderr.contains("not revoked"), "{stderr}");
    assert!(String::from_utf8(output.stdout).unwrap().is_empty());
}

#[tokio::test]
async fn inbox_subscribe_accepts_wake_filter_without_receive_filter() {
    let fixture = Fixture::new().await;
    fixture.respond(StatusCode::OK, json!({"ok": true}));
    assert_json_output(
        run(fixture.caller_command(&["subscribe", "example.updates", "--wake-filter", "{}"])).await,
        &json!({"ok": true}),
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0],
        Method::POST,
        "/api/control/agents/fixture-agent/inbox/subscriptions",
        Some(CALLER),
        Some(json!({
            "event_name": "example.updates",
            "arguments": {},
            "filters": { "wake": {} }
        })),
    );
}

#[tokio::test]
async fn inbox_filter_flags_reject_invalid_json_before_http() {
    let fixture = Fixture::new().await;
    for args in [
        ["sub", "add", "example.updates", "--wake-filter", "["],
        ["webhook", "url", "--name", "example", "--receive-filter"],
    ] {
        let output = run(fixture.caller_command(&args)).await;
        assert_eq!(output.status.code(), Some(2));
    }
    let output = run(fixture.caller_command(&["webhook", "url", "--receive-filter", "[]"])).await;
    assert_eq!(output.status.code(), Some(2));
    assert!(fixture.requests().is_empty());
}

#[tokio::test]
async fn mcp_list_tools_and_call_hit_expected_routes_with_caller_context() {
    let fixture = Fixture::new().await;
    fixture.respond(StatusCode::OK, json!({"ok": true, "items": []}));
    fixture.respond(
        StatusCode::OK,
        json!({"ok": true, "connector_id": "github-work", "tools": []}),
    );
    fixture.respond(
        StatusCode::OK,
        json!({"ok": true, "is_error": false, "content": []}),
    );

    let make_mcp_cmd = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
        command
            .env_clear()
            .env("HOME", fixture.home.path())
            .env("HOLON_HOME", fixture.home.path())
            .env("HOLON_HTTP_ADDR", fixture.addr.to_string())
            .env("HOLON_CONTROL_TOKEN", "fixture-token")
            .env("HOLON_AGENT_ID", "fixture-cli-config")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .env(HOLON_CALLER_AGENT_ID_ENV, CALLER)
            .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction")
            .current_dir(fixture.home.path())
            .kill_on_drop(true)
            .arg("mcp")
            .args(args);
        command
    };

    assert_json_output(
        run(make_mcp_cmd(&["list"])).await,
        &json!({"ok": true, "items": []}),
    );
    assert_json_output(
        run(make_mcp_cmd(&["tools", "github-work"])).await,
        &json!({"ok": true, "connector_id": "github-work", "tools": []}),
    );
    assert_json_output(
        run(make_mcp_cmd(&[
            "call",
            "github-work",
            "get_pr",
            "--arg",
            "number=42",
            "--arg",
            "repo=holon-run/holon",
        ]))
        .await,
        &json!({"ok": true, "is_error": false, "content": []}),
    );

    let requests = fixture.requests();
    assert_eq!(requests.len(), 3);
    assert_request(
        &requests[0],
        Method::GET,
        "/api/control/agents/fixture-agent/connectors",
        Some(CALLER),
        None,
    );
    assert_request(
        &requests[1],
        Method::GET,
        "/api/control/agents/fixture-agent/connectors/github-work/tools",
        Some(CALLER),
        None,
    );
    assert_request(
        &requests[2],
        Method::POST,
        "/api/control/agents/fixture-agent/connectors/github-work/tools/call",
        Some(CALLER),
        Some(json!({
            "tool_name": "get_pr",
            "arguments": { "number": 42, "repo": "holon-run/holon" }
        })),
    );
}

#[tokio::test]
async fn inbox_follow_pr_creates_narrow_feeds_and_reuses_compatible_subscriptions() {
    let fixture = Fixture::new().await;
    fixture.respond(
        StatusCode::OK,
        json!({
            "ok": true,
            "agent_id": CALLER,
            "items": [{
                "connector_id": "github-work",
                "transport": "stdio",
                "has_credential_profile": true,
                "granted_tools": ["*"],
                "granted_events": ["*"],
                "source": "canonical",
                "access_scope": "direct"
            }]
        }),
    );
    fixture.respond(
        StatusCode::OK,
        json!({
            "ok": true,
            "agent_id": CALLER,
            "items": [{
                "binding_id": "mcp:existing-activity",
                "owner_agent_id": CALLER,
                "connector_id": "github-work",
                "event_name": "github.pr.activity",
                "arguments": { "repo": "holon-run/holon", "number": 42 },
                "delivery_mode": "poll",
                "status": "active",
                "notify_policy": "coalesced",
                "quiet_window_ms": 60000,
                "max_hold_ms": 180000,
                "retire_on_terminal": true
            }]
        }),
    );
    fixture.respond(
        StatusCode::OK,
        json!({
            "ok": true,
            "agent_id": CALLER,
            "binding_id": "mcp:new-checks",
            "status": "active",
            "created": true
        }),
    );

    assert_json_output(
        run(fixture.caller_command(&["follow-pr", "holon-run/holon#42"])).await,
        &json!({
            "ok": true,
            "agent_id": CALLER,
            "connector_id": "github-work",
            "repo": "holon-run/holon",
            "number": 42,
            "subscriptions": [
                {
                    "event_name": "github.pr.activity",
                    "binding_id": "mcp:existing-activity",
                    "status": "active",
                    "action": "reused"
                },
                {
                    "event_name": "github.pr.checks_settled",
                    "binding_id": "mcp:new-checks",
                    "status": "active",
                    "action": "created"
                }
            ]
        }),
    );

    let requests = fixture.requests();
    assert_eq!(requests.len(), 3);
    assert_request(
        &requests[2],
        Method::POST,
        &format!("{BASE}/subscriptions"),
        Some(CALLER),
        Some(json!({
            "event_name": "github.pr.checks_settled",
            "connector_id": "github-work",
            "arguments": { "repo": "holon-run/holon", "number": 42 },
            "delivery": "poll",
            "policy": "coalesced",
            "retire_on_terminal": true
        })),
    );
}

#[tokio::test]
async fn inbox_follow_pr_preserves_custom_checks_windows() {
    let fixture = Fixture::new().await;
    fixture.respond(
        StatusCode::OK,
        json!({"items": [{
            "connector_id": "github-work", "granted_events": ["*"], "granted_tools": ["*"]
        }]}),
    );
    let feed = |name: &str, quiet: u64, hold: u64| {
        json!({
            "binding_id": format!("mcp:{name}"), "owner_agent_id": CALLER,
            "connector_id": "github-work", "event_name": format!("github.pr.{name}"),
            "arguments": {"repo":"holon-run/holon","number":42},
            "delivery_mode":"poll","status":"active","notify_policy":"coalesced",
            "quiet_window_ms":quiet,"max_hold_ms":hold,"retire_on_terminal":true
        })
    };
    fixture.respond(
        StatusCode::OK,
        json!({"items":[
            feed("activity", 60_000, 180_000), feed("checks_settled", 1_000, 3_000)
        ]}),
    );
    let output = run(fixture.caller_command(&["follow-pr", "holon-run/holon#42"])).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["subscriptions"][1]["action"], "reused");
    assert_eq!(fixture.requests().len(), 2);
}

#[tokio::test]
async fn inbox_follow_pr_fails_on_conflict_without_mutating() {
    let fixture = Fixture::new().await;
    fixture.respond(
        StatusCode::OK,
        json!({
            "ok": true,
            "agent_id": CALLER,
            "items": [{
                "connector_id": "github-work",
                "transport": "stdio",
                "has_credential_profile": true,
                "granted_tools": ["*"],
                "granted_events": ["*"]
            }]
        }),
    );
    fixture.respond(
        StatusCode::OK,
        json!({
            "ok": true,
            "agent_id": CALLER,
            "items": [{
                "binding_id": "mcp:conflict-checks",
                "owner_agent_id": CALLER,
                "connector_id": "github-work",
                "event_name": "github.pr.checks_settled",
                "arguments": { "repo": "holon-run/holon", "number": 42 },
                "delivery_mode": "poll",
                "status": "active",
                "notify_policy": "quiet",
                "retire_on_terminal": true
            }]
        }),
    );

    let output = run(fixture.caller_command(&[
        "follow-pr",
        "holon-run/holon#42",
        "--connector",
        "github-work",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("conflicting notify_policy"), "{stderr}");
    // Must stop before sending any POST /subscriptions mutation.
    assert_eq!(fixture.requests().len(), 2);
}

#[tokio::test]
async fn inbox_follow_pr_rolls_back_newly_created_subscription_on_partial_failure() {
    let fixture = Fixture::new().await;
    fixture.respond(
        StatusCode::OK,
        json!({
            "ok": true,
            "agent_id": CALLER,
            "items": [{
                "connector_id": "github-work",
                "transport": "stdio",
                "has_credential_profile": true,
                "granted_tools": ["*"],
                "granted_events": ["*"]
            }]
        }),
    );
    fixture.respond(
        StatusCode::OK,
        json!({ "ok": true, "agent_id": CALLER, "items": [] }),
    );
    fixture.respond(
        StatusCode::OK,
        json!({
            "ok": true,
            "agent_id": CALLER,
            "binding_id": "mcp:created-activity",
            "status": "active",
            "created": true
        }),
    );
    fixture.respond(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({ "code": "mcp_unsupported_capability", "error": "checks_settled unavailable" }),
    );
    fixture.respond(
        StatusCode::OK,
        json!({ "ok": true, "binding_id": "mcp:created-activity", "status": "revoked" }),
    );

    let output = run(fixture.caller_command(&["follow-pr", "holon-run/holon#42"])).await;
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("rolled back"), "{stderr}");

    let requests = fixture.requests();
    assert_eq!(requests.len(), 5);
    assert_request(
        &requests[4],
        Method::DELETE,
        &format!("{BASE}/subscriptions/mcp:created-activity"),
        Some(CALLER),
        None,
    );
}

#[tokio::test]
async fn inbox_follow_pr_rejects_missing_access_and_malformed_pr_ref() {
    let fixture = Fixture::new().await;
    let bad = run(fixture.caller_command(&["follow-pr", "not-a-pr-ref"])).await;
    assert_eq!(bad.status.code(), Some(1));
    assert!(fixture.requests().is_empty());

    fixture.respond(
        StatusCode::OK,
        json!({ "ok": true, "agent_id": CALLER, "items": [] }),
    );
    let denied = run(fixture.caller_command(&[
        "follow-pr",
        "holon-run/holon#42",
        "--connector",
        "github-work",
    ]))
    .await;
    assert_eq!(denied.status.code(), Some(1));
    let stderr = String::from_utf8(denied.stderr).unwrap();
    assert!(stderr.contains("does not have access"), "{stderr}");
}
