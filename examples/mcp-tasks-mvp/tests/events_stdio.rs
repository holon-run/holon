use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use holon_mcp_tasks_mvp::events::PROFILE;
use rmcp::{
    model::*,
    service::{ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService},
    ServiceError,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

type Client = RunningService<RoleClient, ClientConfig>;
const BUDGET: Duration = Duration::from_secs(5);
const SUBJECT: &str = "repo/run/42/attempt/1";

struct Fixture {
    directory: TempDir,
}

impl Fixture {
    fn new(events: &[Value]) -> Self {
        let fixture = Self {
            directory: tempfile::tempdir().unwrap(),
        };
        fixture.write(events);
        fixture
    }

    fn database(&self) -> PathBuf {
        self.directory.path().join("events.sqlite")
    }

    fn events(&self) -> PathBuf {
        self.directory.path().join("events.json")
    }

    fn write(&self, events: &[Value]) {
        self.write_bytes(&serde_json::to_vec(events).unwrap());
    }

    fn write_bytes(&self, bytes: &[u8]) {
        let pending = self.directory.path().join("events.pending");
        std::fs::write(&pending, bytes).unwrap();
        std::fs::rename(pending, self.events()).unwrap();
    }

    fn command(&self) -> Command {
        // Only the known local fixture is launched, without inherited secrets,
        // a shell, a Holon daemon, downloads or a real CI service.
        let mut command = Command::new(env!("CARGO_BIN_EXE_holon-mcp-events"));
        command
            .args([self.database(), self.events()])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        command
    }

    async fn connect(&self) -> Session {
        let mut child = self.command().spawn().unwrap();
        let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let client = timeout(
            BUDGET,
            ClientConfig::new(
                ClientCapabilities::default(),
                Implementation::new("holon-events-test-host", "0.1.0"),
            )
            .serve_with_lifecycle(
                transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            ),
        )
        .await
        .expect("stdio discovery timed out")
        .unwrap();
        assert!(!client.peer_info().unwrap().capabilities.supports_tasks());
        let session = Session { client, child };
        // No subscription tool is called until the profile has been accepted.
        let description = session.call("holon.events.describe", json!({})).await;
        assert_eq!(description["profile"], PROFILE, "unsupported event profile");
        session
    }
}

struct Session {
    client: Client,
    child: Child,
}

impl Session {
    async fn rpc(&self, name: &str, arguments: Value) -> Result<CallToolResult, ServiceError> {
        let response = timeout(
            BUDGET,
            self.client.call_tool_once(
                CallToolRequestParams::new(name.to_owned())
                    .with_arguments(arguments.as_object().unwrap().clone()),
            ),
        )
        .await
        .expect("tools/call timed out")?;
        match response {
            CallToolResponse::Complete(result) => Ok(result),
            other => panic!("event tools must be ordinary synchronous MCP tools: {other:?}"),
        }
    }

    async fn call(&self, name: &str, arguments: Value) -> Value {
        let result = self.rpc(name, arguments).await.unwrap();
        assert_ne!(result.is_error, Some(true));
        let value = result.structured_content.unwrap();
        let fallback: Value =
            serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(
            fallback, value,
            "text fallback must match structuredContent"
        );
        value
    }

    async fn error(&self, name: &str, arguments: Value, code: &str) {
        let error = self.rpc(name, arguments).await.unwrap_err();
        let ServiceError::McpError(error) = error else {
            panic!("expected an explicit MCP error: {error}");
        };
        assert_eq!(error.data.as_ref().unwrap()["code"], code);
        assert!(error.message.starts_with(&format!("{code}:")));
    }

    async fn ensure(&self, key: &str, subject: &str) -> Value {
        self.call("holon.events.ensure", ensure_args(key, subject))
            .await
    }

    async fn read(&self, subscription: &Value, after: u64, limit: u32) -> Value {
        let page = self
            .call("holon.events.read", read_args(subscription, after, limit))
            .await;
        let next_cursor = page["next_cursor"].as_u64().unwrap();
        assert!(next_cursor >= after);
        let mut previous = after;
        for delivery in page["events"].as_array().unwrap() {
            let cursor = delivery["cursor"].as_u64().unwrap();
            assert!(cursor > previous);
            assert!(cursor <= next_cursor);
            previous = cursor;
        }
        page
    }

    async fn ack(&self, subscription: &Value, through: u64) -> Value {
        self.call("holon.events.ack", ack_args(subscription, through))
            .await
    }

    async fn stop(mut self) {
        timeout(BUDGET, self.client.cancel())
            .await
            .expect("client shutdown timed out")
            .unwrap();
        let status = timeout(BUDGET, self.child.wait())
            .await
            .expect("fixture did not stop on EOF")
            .unwrap();
        assert!(status.success(), "unexpected fixture exit: {status}");
    }

    async fn crash(mut self) {
        timeout(BUDGET, self.child.kill()).await.unwrap().unwrap();
        timeout(BUDGET, self.child.wait()).await.unwrap().unwrap();
        timeout(BUDGET, self.client.cancel())
            .await
            .unwrap()
            .unwrap();
    }
}

fn event(id: &str, subject: &str) -> Value {
    json!({
        "event_id": id,
        "source_id": "fake-ci",
        "event_type": "ci.completed",
        "subject": subject,
        "occurred_at": "2026-11-08T12:00:00Z",
        "data": {"conclusion": "success", "run_id": 42}
    })
}

fn ensure_args(key: &str, subject: &str) -> Value {
    json!({"request_key": key, "source_id": "fake-ci", "subject": subject})
}

fn reference(subscription: &Value) -> Value {
    json!({
        "subscription_id": subscription["subscription_id"],
        "generation": subscription["generation"]
    })
}

fn read_args(subscription: &Value, after: u64, limit: u32) -> Value {
    let mut args = reference(subscription);
    args["after"] = json!(after);
    args["limit"] = json!(limit);
    args
}

fn ack_args(subscription: &Value, through: u64) -> Value {
    let mut args = reference(subscription);
    args["through"] = json!(through);
    args
}

#[tokio::test]
async fn ordinary_tools_publish_strict_schemas_and_describe_profile() {
    let fixture = Fixture::new(&[]);
    let session = fixture.connect().await;
    let tools = timeout(BUDGET, session.client.list_all_tools())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        [
            "holon.events.describe",
            "holon.events.ensure",
            "holon.events.status",
            "holon.events.cancel",
            "holon.events.read",
            "holon.events.ack"
        ]
    );
    for tool in &tools {
        assert_eq!(tool.input_schema["type"], "object");
        assert_eq!(tool.input_schema["additionalProperties"], false);
        assert!(
            tool.output_schema.is_some(),
            "{} needs an output schema",
            tool.name
        );
    }
    let read = tools
        .iter()
        .find(|tool| tool.name == "holon.events.read")
        .unwrap();
    assert_eq!(
        read.input_schema["properties"]["limit"]["minimum"].as_f64(),
        Some(1.0)
    );
    assert_eq!(
        read.input_schema["properties"]["limit"]["maximum"].as_f64(),
        Some(100.0)
    );
    let description = session.call("holon.events.describe", json!({})).await;
    assert_eq!(description["profile"], PROFILE);
    assert_eq!(description["replay_from_start"], true);
    assert_eq!(description["reads_acknowledge"], false);
    assert_eq!(description["max_read_limit"], 100);
    assert_eq!(description["retention"], "until_database_removed");
    assert_eq!(description["sources"].as_array().unwrap().len(), 1);
    let source = &description["sources"][0];
    assert_eq!(source["source_id"], "fake-ci");
    assert_eq!(source["event_types"], json!(["ci.completed"]));
    assert_eq!(
        source["filter_schema"]["properties"]["subject"]["type"],
        "string"
    );
    assert_eq!(source["event_schema"]["additionalProperties"], false);
    assert_eq!(
        source["event_schema"]["properties"]["data"]["type"],
        "object"
    );
    for field in ["agent_id", "work_item_id", "trust"] {
        assert!(source["event_schema"]["properties"].get(field).is_none());
    }
    session.stop().await;
}

#[tokio::test]
async fn reading_repeats_without_ack_and_ack_is_monotonic_without_deletion() {
    let fixture = Fixture::new(&[event("one", SUBJECT), event("two", SUBJECT)]);
    let session = fixture.connect().await;
    let subscription = session.ensure("reader", SUBJECT).await;
    session
        .error(
            "holon.events.ack",
            ack_args(&subscription, 1),
            "invalid_cursor",
        )
        .await;
    // Even a retained but never delivered cursor cannot skip unread history.
    session
        .error(
            "holon.events.read",
            read_args(&subscription, 1, 1),
            "invalid_cursor",
        )
        .await;
    let first = session.read(&subscription, 0, 1).await;
    assert_eq!(first["events"][0]["cursor"], 1);
    assert_eq!(first["events"][0]["event"]["event_id"], "one");
    assert_eq!(first["next_cursor"], 1);
    assert_eq!(session.read(&subscription, 0, 1).await, first);
    assert_eq!(session.ack(&subscription, 0).await["acked_cursor"], 0);
    let second = session.read(&subscription, 1, 1).await;
    assert_eq!(second["events"][0]["cursor"], 2);
    assert_eq!(second["events"][0]["event"]["event_id"], "two");
    assert_eq!(session.ack(&subscription, 2).await["acked_cursor"], 2);
    assert_eq!(session.ack(&subscription, 2).await["acked_cursor"], 2);
    assert_eq!(session.ack(&subscription, 1).await["acked_cursor"], 2);
    assert_eq!(session.read(&subscription, 0, 1).await, first);
    let replay = session.read(&subscription, 0, 100).await;
    assert_eq!(
        replay["events"],
        json!([
            {"cursor": 1, "event": event("one", SUBJECT)},
            {"cursor": 2, "event": event("two", SUBJECT)}
        ])
    );
    assert_eq!(replay["next_cursor"], 2);
    assert_eq!(session.ack(&subscription, 0).await["acked_cursor"], 2);
    let empty = session.read(&subscription, 2, 100).await;
    assert_eq!(empty["events"], json!([]));
    assert_eq!(empty["next_cursor"], 2);
    for cursor in [3, u64::MAX] {
        session
            .error(
                "holon.events.read",
                read_args(&subscription, cursor, 1),
                "invalid_cursor",
            )
            .await;
        session
            .error(
                "holon.events.ack",
                ack_args(&subscription, cursor),
                "invalid_cursor",
            )
            .await;
    }
    for limit in [0, 101, u32::MAX] {
        session
            .error(
                "holon.events.read",
                read_args(&subscription, 0, limit),
                "invalid_limit",
            )
            .await;
    }
    session.stop().await;
}

#[tokio::test]
async fn restart_replays_early_and_offline_events_with_persisted_cursors_and_ack() {
    let early = event("early", SUBJECT);
    let fixture = Fixture::new(std::slice::from_ref(&early));
    let session = fixture.connect().await;
    let subscription = session.ensure("restart", SUBJECT).await;
    assert_eq!(subscription["start_cursor"], 0);
    assert_eq!(
        session.read(&subscription, 0, 100).await["events"][0]["event"],
        early
    );
    assert_eq!(session.ack(&subscription, 1).await["acked_cursor"], 1);
    session.crash().await;

    let offline = event("offline", SUBJECT);
    fixture.write(&[early.clone(), offline.clone()]);
    let session = fixture.connect().await;
    assert_eq!(session.ensure("restart", SUBJECT).await, subscription);
    assert_eq!(session.ack(&subscription, 0).await["acked_cursor"], 1);
    let page = session.read(&subscription, 1, 100).await;
    assert_eq!(page["events"], json!([{"cursor": 2, "event": offline}]));
    assert_eq!(page["next_cursor"], 2);
    assert_eq!(session.ack(&subscription, 2).await["acked_cursor"], 2);
    session.crash().await;

    // Retained history does not depend on the fixture continuing to list it.
    fixture.write(&[]);
    let session = fixture.connect().await;
    assert_eq!(session.ensure("restart", SUBJECT).await, subscription);
    assert_eq!(session.ack(&subscription, 0).await["acked_cursor"], 2);
    let fresh = session.ensure("new-replay", SUBJECT).await;
    let replay = session.read(&fresh, 0, 100).await;
    assert_eq!(replay["events"].as_array().unwrap().len(), 2);
    assert_eq!(replay["events"][0]["event"], early);
    assert_eq!(
        session.read(&subscription, 2, 100).await["events"],
        json!([])
    );
    session.stop().await;
}

#[tokio::test]
async fn exact_subjects_and_subscription_read_ack_state_are_isolated() {
    let fixture = Fixture::new(&[
        event("a1", SUBJECT),
        event("b1", "different-subject"),
        event("a2", SUBJECT),
    ]);
    let session = fixture.connect().await;
    let first = session.ensure("first", SUBJECT).await;
    let second = session.ensure("second", SUBJECT).await;
    let other = session.ensure("other", "different-subject").await;
    assert_ne!(first["subscription_id"], second["subscription_id"]);
    assert_ne!(first["generation"], second["generation"]);
    assert_eq!(session.ensure("first", SUBJECT).await, first);
    let page = session.read(&first, 0, 100).await;
    assert_eq!(page["events"].as_array().unwrap().len(), 2);
    assert_eq!(page["events"][0]["cursor"], 1);
    assert_eq!(
        page["events"][1]["cursor"], 2,
        "global sequence must not leak"
    );
    assert_eq!(session.ack(&first, 2).await["acked_cursor"], 2);
    session
        .error(
            "holon.events.read",
            read_args(&second, 2, 100),
            "invalid_cursor",
        )
        .await;
    session
        .error("holon.events.ack", ack_args(&second, 2), "invalid_cursor")
        .await;
    session
        .error("holon.events.ack", ack_args(&other, 1), "invalid_cursor")
        .await;
    assert_eq!(session.ack(&second, 0).await["acked_cursor"], 0);
    let other_page = session.read(&other, 0, 100).await;
    assert_eq!(
        other_page["events"],
        json!([{"cursor": 1, "event": event("b1", "different-subject")}])
    );
    assert_eq!(
        session.read(&second, 0, 100).await["events"],
        page["events"]
    );
    let mut swapped = reference(&second);
    swapped["generation"] = first["generation"].clone();
    session
        .error("holon.events.status", swapped, "stale_generation")
        .await;
    session
        .error(
            "holon.events.ensure",
            ensure_args("first", "different-subject"),
            "request_conflict",
        )
        .await;
    let mut unknown_source = ensure_args("first", SUBJECT);
    unknown_source["source_id"] = json!("unknown");
    session
        .error("holon.events.ensure", unknown_source, "request_conflict")
        .await;
    session.stop().await;
}

#[tokio::test]
async fn cancellation_survives_restart_and_does_not_consume_other_subscriptions() {
    let fixture = Fixture::new(&[]);
    let session = fixture.connect().await;
    let cancelled = session.ensure("cancelled", SUBJECT).await;
    let active = session.ensure("active", SUBJECT).await;
    fixture.write(&[event("first", SUBJECT)]);
    assert_eq!(session.read(&cancelled, 0, 100).await["next_cursor"], 1);
    let state = session
        .call("holon.events.cancel", reference(&cancelled))
        .await;
    assert_eq!(state["status"], "cancelled");
    assert_eq!(
        session
            .call("holon.events.cancel", reference(&cancelled))
            .await,
        state
    );
    fixture.write(&[event("first", SUBJECT), event("late", SUBJECT)]);
    session
        .error(
            "holon.events.read",
            read_args(&cancelled, 1, 100),
            "subscription_cancelled",
        )
        .await;
    assert_eq!(session.ensure("cancelled", SUBJECT).await, state);
    assert_eq!(
        session
            .call("holon.events.status", reference(&cancelled))
            .await,
        state
    );
    assert_eq!(
        session.read(&active, 0, 100).await["events"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(session.ack(&cancelled, 1).await["acked_cursor"], 1);
    session
        .error(
            "holon.events.ack",
            ack_args(&cancelled, 2),
            "invalid_cursor",
        )
        .await;
    session.crash().await;

    let session = fixture.connect().await;
    assert_eq!(session.ensure("cancelled", SUBJECT).await, state);
    session
        .error(
            "holon.events.read",
            read_args(&cancelled, 0, 100),
            "subscription_cancelled",
        )
        .await;
    let replacement = session.ensure("replacement", SUBJECT).await;
    assert_ne!(replacement["subscription_id"], cancelled["subscription_id"]);
    assert_eq!(replacement["status"], "active");
    assert_eq!(session.read(&replacement, 0, 100).await["next_cursor"], 2);
    session.stop().await;
}

#[tokio::test]
async fn stable_ids_deduplicate_and_conflicts_roll_back_the_entire_import_and_ensure() {
    let original = event("stable", SUBJECT);
    let fixture = Fixture::new(&[original.clone(), original.clone()]);
    let session = fixture.connect().await;
    let subscription = session.ensure("dedup", SUBJECT).await;
    assert_eq!(session.read(&subscription, 0, 100).await["next_cursor"], 1);
    let fresh = event("fresh", SUBJECT);
    let mut conflicting = original.clone();
    conflicting["data"]["conclusion"] = json!("failure");
    fixture.write(&[fresh.clone(), conflicting]);
    session
        .error(
            "holon.events.read",
            read_args(&subscription, 1, 100),
            "event_conflict",
        )
        .await;
    session
        .error(
            "holon.events.ensure",
            ensure_args("rolled-back", SUBJECT),
            "event_conflict",
        )
        .await;
    let connection = Connection::open(fixture.database()).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM event_log", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM event_subscriptions", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    drop(connection);
    fixture.write(&[]);
    assert_eq!(
        session.read(&subscription, 1, 100).await["events"],
        json!([])
    );
    fixture.write(&[fresh.clone(), original.clone(), fresh.clone()]);
    let page = session.read(&subscription, 1, 100).await;
    assert_eq!(page["events"], json!([{"cursor": 2, "event": fresh}]));
    let recovered = session.ensure("rolled-back", SUBJECT).await;
    assert_eq!(session.read(&recovered, 0, 100).await["next_cursor"], 2);
    session.stop().await;
}

#[tokio::test]
async fn invalid_arguments_sources_generations_and_limits_are_explicit_errors() {
    let fixture = Fixture::new(&[]);
    let session = fixture.connect().await;
    let subscription = session.ensure("valid", SUBJECT).await;
    session
        .error(
            "holon.events.ensure",
            json!({"request_key": "unknown", "source_id": "missing", "subject": SUBJECT}),
            "unknown_source",
        )
        .await;
    session
        .error(
            "holon.events.ensure",
            ensure_args("", SUBJECT),
            "invalid_arguments",
        )
        .await;
    session
        .error(
            "holon.events.ensure",
            ensure_args("empty", ""),
            "invalid_arguments",
        )
        .await;
    session
        .error("holon.events.ensure", json!({}), "invalid_arguments")
        .await;
    session.error("not-a-tool", json!({}), "unknown_tool").await;
    for (name, mut args) in [
        ("holon.events.describe", json!({})),
        ("holon.events.ensure", ensure_args("unexpected", SUBJECT)),
        ("holon.events.status", reference(&subscription)),
        ("holon.events.cancel", reference(&subscription)),
        ("holon.events.read", read_args(&subscription, 0, 1)),
        ("holon.events.ack", ack_args(&subscription, 0)),
    ] {
        args["agent_id"] = json!("must-not-route");
        session.error(name, args, "invalid_arguments").await;
    }
    for (name, args) in [
        ("holon.events.status", reference(&subscription)),
        ("holon.events.cancel", reference(&subscription)),
        ("holon.events.read", read_args(&subscription, 0, 1)),
        ("holon.events.ack", ack_args(&subscription, 0)),
    ] {
        let mut stale = args.clone();
        stale["generation"] = json!("expired-generation");
        session.error(name, stale, "stale_generation").await;
        let mut unknown = args;
        unknown["subscription_id"] = json!("missing-subscription");
        session.error(name, unknown, "unknown_subscription").await;
    }
    for (field, value) in [
        ("after", json!(-1)),
        ("after", json!(1.5)),
        ("limit", json!(-1)),
        ("limit", json!(u64::MAX)),
    ] {
        let mut args = read_args(&subscription, 0, 1);
        args[field] = value;
        session
            .error("holon.events.read", args, "invalid_arguments")
            .await;
    }
    assert_eq!(
        session
            .call("holon.events.status", reference(&subscription))
            .await["status"],
        "active"
    );
    session.stop().await;
}

#[tokio::test]
async fn malformed_unavailable_or_authority_bearing_fixtures_never_import() {
    let fixture = Fixture::new(&[]);
    let session = fixture.connect().await;
    let subscription = session.ensure("fixture-errors", SUBJECT).await;
    fixture.write_bytes(b"{broken");
    session
        .error(
            "holon.events.read",
            read_args(&subscription, 0, 1),
            "invalid_fixture",
        )
        .await;
    session
        .error(
            "holon.events.ensure",
            ensure_args("broken", SUBJECT),
            "invalid_fixture",
        )
        .await;
    std::fs::remove_file(fixture.events()).unwrap();
    session
        .error(
            "holon.events.read",
            read_args(&subscription, 0, 1),
            "fixture_unavailable",
        )
        .await;
    session
        .error(
            "holon.events.ensure",
            ensure_args("unavailable", SUBJECT),
            "fixture_unavailable",
        )
        .await;
    for (field, value, code) in [
        ("agent_id", json!("untrusted-agent"), "invalid_fixture"),
        ("work_item_id", json!("untrusted-work"), "invalid_fixture"),
        ("trust", json!("operator"), "invalid_fixture"),
        ("extra", json!(true), "invalid_fixture"),
        ("data", json!([]), "invalid_fixture"),
        ("source_id", json!("unknown"), "unknown_source"),
        ("event_type", json!("unknown"), "unknown_event_type"),
        ("occurred_at", json!("not-a-timestamp"), "invalid_event"),
        ("event_id", json!(""), "invalid_event"),
        ("subject", json!(""), "invalid_event"),
    ] {
        let mut invalid = event("invalid", SUBJECT);
        invalid[field] = value;
        fixture.write(&[invalid]);
        session
            .error("holon.events.read", read_args(&subscription, 0, 1), code)
            .await;
    }
    fixture.write(&[]);
    assert_eq!(
        session.read(&subscription, 0, 100).await["events"],
        json!([])
    );
    session.stop().await;
}

#[tokio::test]
async fn maximum_page_size_is_enforced_without_losing_the_remainder() {
    let events: Vec<_> = (0..101)
        .map(|index| event(&format!("event-{index}"), SUBJECT))
        .collect();
    let fixture = Fixture::new(&events);
    let session = fixture.connect().await;
    let subscription = session.ensure("large", SUBJECT).await;
    let first = session.read(&subscription, 0, 100).await;
    assert_eq!(first["events"].as_array().unwrap().len(), 100);
    assert_eq!(first["next_cursor"], 100);
    let second = session.read(&subscription, 100, 100).await;
    assert_eq!(
        second["events"],
        json!([{"cursor": 101, "event": events[100]}])
    );
    assert_eq!(second["next_cursor"], 101);
    session.stop().await;
}

#[tokio::test]
async fn lost_ensure_response_reconnects_to_the_committed_identity_and_generation() {
    let fixture = Fixture::new(&[event("early", SUBJECT)]);
    let mut child = fixture.command().spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2026-07-28", "capabilities": {},
            "clientInfo": {"name": "lost-response-fixture", "version": "0.1.0"}
        }
    });
    timeout(
        BUDGET,
        input.write_all(format!("{initialize}\n").as_bytes()),
    )
    .await
    .unwrap()
    .unwrap();
    timeout(BUDGET, output.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let initialized: Value = serde_json::from_str(&line).unwrap();
    assert!(initialized.get("result").is_some(), "{initialized}");
    let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let describe = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "holon.events.describe", "arguments": {}}
    });
    timeout(
        BUDGET,
        input.write_all(format!("{notification}\n{describe}\n").as_bytes()),
    )
    .await
    .unwrap()
    .unwrap();
    line.clear();
    timeout(BUDGET, output.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let description: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        description["result"]["structuredContent"]["profile"],
        PROFILE
    );
    let ensure = json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "holon.events.ensure", "arguments": ensure_args("lost", SUBJECT)}
    });
    timeout(BUDGET, input.write_all(format!("{ensure}\n").as_bytes()))
        .await
        .unwrap()
        .unwrap();
    // Intentionally never read the ensure response. Observe only the durable
    // commit, then kill the service before giving the caller any response.
    let (id, generation) = timeout(BUDGET, async {
        loop {
            let connection = Connection::open_with_flags(
                fixture.database(),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            ).unwrap();
            let committed: Option<(String, String)> = connection.query_row(
                "SELECT subscription_id, generation FROM event_subscriptions WHERE request_key = 'lost'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional().unwrap();
            if let Some(identity) = committed {
                break identity;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("ensure did not commit");
    timeout(BUDGET, child.kill()).await.unwrap().unwrap();
    timeout(BUDGET, child.wait()).await.unwrap().unwrap();
    drop(input);
    drop(output);

    let session = fixture.connect().await;
    let retried = session.ensure("lost", SUBJECT).await;
    assert_eq!(retried["subscription_id"], id);
    assert_eq!(retried["generation"], generation);
    assert_eq!(session.ensure("lost", SUBJECT).await, retried);
    assert_eq!(
        session.read(&retried, 0, 100).await["events"][0]["event"]["event_id"],
        "early"
    );
    session.stop().await;
}
