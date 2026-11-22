use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use holon_mcp_tasks_mvp::{CiStatus, Resource, Snapshot, WatchArgs, POLL_MS};
use rmcp::{
    model::*,
    service::{ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService},
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{process::Child, time::timeout};

type Client = RunningService<RoleClient, ClientConfig>;
const BUDGET: Duration = Duration::from_secs(5);

struct Fixture {
    directory: TempDir,
    resource: Resource,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            directory: tempfile::tempdir().unwrap(),
            resource: Resource {
                repository: "holon-run/fake-ci".into(),
                run_id: 42,
                run_attempt: 1,
                head_sha: "a".repeat(40),
            },
        };
        fixture.write(CiStatus::InProgress, None);
        fixture
    }

    fn database(&self) -> PathBuf {
        self.directory.path().join("tasks.sqlite")
    }

    fn snapshot(&self) -> PathBuf {
        self.directory.path().join("ci.json")
    }

    fn write(&self, status: CiStatus, conclusion: Option<&str>) {
        let pending = self.directory.path().join("ci.pending");
        std::fs::write(
            &pending,
            serde_json::to_vec(&Snapshot {
                resource: self.resource.clone(),
                status,
                conclusion: conclusion.map(str::to_owned),
            })
            .unwrap(),
        )
        .unwrap();
        std::fs::rename(pending, self.snapshot()).unwrap();
    }

    fn args(&self, key: &str) -> WatchArgs {
        WatchArgs {
            resource: self.resource.clone(),
            request_key: key.into(),
            timeout_ms: 10_000,
        }
    }

    async fn connect(&self, tasks: bool, crash_after_create: bool) -> Session {
        // Launch only this known, locally built fixture. No inherited tokens,
        // shell, downloads, external service or Holon daemon is involved.
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon-mcp-tasks-mvp"));
        command
            .args([self.database(), self.snapshot()])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if crash_after_create {
            command.arg("--crash-after-create");
        }
        let mut child = command.spawn().unwrap();
        let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let capabilities = if tasks {
            ClientCapabilities::builder().enable_tasks().build()
        } else {
            ClientCapabilities::default()
        };
        let client = timeout(
            BUDGET,
            ClientConfig::new(capabilities, Implementation::new("holon-mvp-host", "0.1.0"))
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
        assert_eq!(
            client.peer_info().unwrap().protocol_version,
            ProtocolVersion::V_2026_07_28
        );
        Session { client, child }
    }
}

struct Session {
    client: Client,
    child: Child,
}

impl Session {
    async fn stop(self) {
        self.stop_expecting(0).await;
    }

    async fn stop_expecting(mut self, code: i32) {
        self.client.cancel().await.unwrap();
        let status = timeout(BUDGET, self.child.wait())
            .await
            .expect("fixture did not stop on EOF")
            .unwrap();
        assert_eq!(status.code(), Some(code), "unexpected fixture exit");
    }

    async fn crash(mut self) {
        self.child.kill().await.unwrap();
        self.child.wait().await.unwrap();
        self.client.cancel().await.unwrap();
    }
}

fn call(name: &'static str, arguments: impl serde::Serialize) -> CallToolRequestParams {
    CallToolRequestParams::new(name).with_arguments(
        serde_json::to_value(arguments)
            .unwrap()
            .as_object()
            .unwrap()
            .clone(),
    )
}

async fn watch(client: &Client, args: WatchArgs) -> Task {
    match timeout(BUDGET, client.call_tool_once(call("ci.watch", args)))
        .await
        .expect("create timed out")
        .unwrap()
    {
        CallToolResponse::Task(created) => {
            assert_eq!(created.result_type, ResultType::TASK);
            created.task
        }
        other => panic!("expected a Tasks handle, got {other:?}"),
    }
}

async fn get(client: &Client, id: &str) -> DetailedTask {
    timeout(BUDGET, client.get_task(GetTaskParams::new(id)))
        .await
        .expect("tasks/get timed out")
        .unwrap()
        .task
}

async fn terminal(client: &Client, id: &str) -> DetailedTask {
    timeout(BUDGET, async {
        loop {
            let task = get(client, id).await;
            if task.status().is_terminal() {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(
                task.task.poll_interval_ms.unwrap_or(POLL_MS),
            ))
            .await;
        }
    })
    .await
    .expect("background observation did not finish within test budget")
}

fn completed(task: DetailedTask) -> Value {
    assert_eq!(task.status(), TaskStatus::Completed);
    match task.payload {
        TaskPayload::Completed { result } => Value::Object(result),
        other => panic!("expected completed result, got {other:?}"),
    }
}

#[tokio::test]
async fn discover_sync_tool_and_tasks_complete_over_real_stdio() {
    let fixture = Fixture::new();
    let session = fixture.connect(true, false).await;
    assert!(session
        .client
        .peer_info()
        .unwrap()
        .capabilities
        .supports_tasks());
    let tools = timeout(BUDGET, session.client.list_all_tools())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(),
        ["ci.get", "ci.watch"]
    );
    let response = timeout(
        BUDGET,
        session
            .client
            .call_tool_once(call("ci.get", &fixture.resource)),
    )
    .await
    .unwrap()
    .unwrap();
    let CallToolResponse::Complete(result) = response else {
        panic!("ci.get must be synchronous");
    };
    assert_eq!(result.structured_content.unwrap()["status"], "in_progress");
    let task = watch(&session.client, fixture.args("first")).await;
    assert_eq!(task.status, TaskStatus::Working);
    fixture.write(CiStatus::Completed, Some("success"));
    let result = completed(terminal(&session.client, &task.task_id).await);
    assert_eq!(result["structuredContent"]["conclusion"], "success");
    assert_eq!(result["structuredContent"]["resource"]["run_id"], 42);
    session.stop().await;
}

#[tokio::test]
async fn ci_failure_is_a_completed_observation_not_a_protocol_failure() {
    let fixture = Fixture::new();
    fixture.write(CiStatus::Completed, Some("failure"));
    let session = fixture.connect(true, false).await;
    let task = watch(&session.client, fixture.args("already-failed")).await;
    let result = completed(terminal(&session.client, &task.task_id).await);
    assert_eq!(result["structuredContent"]["conclusion"], "failure");
    assert_eq!(result["isError"], false);
    session.stop().await;
}

#[tokio::test]
async fn duplicate_request_is_idempotent_but_changed_request_is_rejected() {
    let fixture = Fixture::new();
    let session = fixture.connect(true, false).await;
    let args = fixture.args("same-key");
    let first = watch(&session.client, args.clone()).await;
    let duplicate = watch(&session.client, args.clone()).await;
    assert_eq!(first.task_id, duplicate.task_id);
    let mut changed = args;
    changed.resource.run_attempt += 1;
    assert!(timeout(
        BUDGET,
        session.client.call_tool_once(call("ci.watch", changed))
    )
    .await
    .unwrap()
    .is_err());
    session.stop().await;
}

#[tokio::test]
async fn lost_creation_reply_is_recovered_by_key_after_process_restart() {
    let fixture = Fixture::new();
    let session = fixture.connect(true, true).await;
    assert!(timeout(
        BUDGET,
        session
            .client
            .call_tool_once(call("ci.watch", fixture.args("lost-reply"))),
    )
    .await
    .unwrap()
    .is_err());
    session.stop_expecting(86).await;
    let connection = rusqlite::Connection::open(fixture.database()).unwrap();
    let persisted: String = connection
        .query_row("SELECT id FROM tasks", [], |row| row.get(0))
        .unwrap();
    let session = fixture.connect(true, false).await;
    let recovered = watch(&session.client, fixture.args("lost-reply")).await;
    assert_eq!(recovered.task_id, persisted);
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    fixture.write(CiStatus::Completed, Some("success"));
    completed(terminal(&session.client, &persisted).await);
    session.stop().await;
}

#[tokio::test]
async fn both_host_and_plugin_can_restart_and_retrieve_the_same_result() {
    let fixture = Fixture::new();
    let session = fixture.connect(true, false).await;
    let task = watch(&session.client, fixture.args("restart")).await;
    session.crash().await;
    fixture.write(CiStatus::Completed, Some("success"));
    let session = fixture.connect(true, false).await;
    let final_task = terminal(&session.client, &task.task_id).await;
    let duplicate = get(&session.client, &task.task_id).await;
    assert_eq!(final_task, duplicate);
    completed(final_task.clone());
    session.crash().await;
    let session = fixture.connect(true, false).await;
    assert_eq!(get(&session.client, &task.task_id).await, final_task);
    session.stop().await;
}

#[tokio::test]
async fn cancellation_is_durable_and_two_tasks_do_not_share_terminal_state() {
    let fixture = Fixture::new();
    let session = fixture.connect(true, false).await;
    let cancelled = watch(&session.client, fixture.args("cancel")).await;
    let other = watch(&session.client, fixture.args("independent")).await;
    assert_ne!(cancelled.task_id, other.task_id);
    timeout(
        BUDGET,
        session
            .client
            .cancel_task(CancelTaskParams::new(&cancelled.task_id)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        get(&session.client, &cancelled.task_id).await.status(),
        TaskStatus::Cancelled
    );
    assert_eq!(
        get(&session.client, &other.task_id).await.status(),
        TaskStatus::Working
    );
    session.crash().await;
    fixture.write(CiStatus::Completed, Some("success"));
    let session = fixture.connect(true, false).await;
    completed(terminal(&session.client, &other.task_id).await);
    assert_eq!(
        get(&session.client, &cancelled.task_id).await.status(),
        TaskStatus::Cancelled
    );
    session.stop().await;
}

#[tokio::test]
async fn an_old_resource_version_is_never_reported_as_the_requested_run() {
    let mut fixture = Fixture::new();
    let session = fixture.connect(true, false).await;
    let task = watch(&session.client, fixture.args("version")).await;
    fixture.resource.run_attempt += 1;
    fixture.write(CiStatus::Completed, Some("success"));
    let failed = terminal(&session.client, &task.task_id).await;
    assert_eq!(failed.status(), TaskStatus::Failed);
    assert!(serde_json::to_string(&failed)
        .unwrap()
        .contains("version mismatch"));
    session.stop().await;
}

#[tokio::test]
async fn timeout_includes_plugin_downtime_and_does_not_become_success() {
    let fixture = Fixture::new();
    let session = fixture.connect(true, false).await;
    let mut args = fixture.args("deadline");
    args.timeout_ms = 100;
    let task = watch(&session.client, args).await;
    session.crash().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    fixture.write(CiStatus::Completed, Some("success"));
    let session = fixture.connect(true, false).await;
    let failed = terminal(&session.client, &task.task_id).await;
    assert_eq!(failed.status(), TaskStatus::Failed);
    assert!(serde_json::to_string(&failed)
        .unwrap()
        .contains("deadline exceeded"));
    session.stop().await;
}

#[tokio::test]
async fn unsupported_tasks_and_invalid_requests_fail_explicitly() {
    let fixture = Fixture::new();
    let session = fixture.connect(false, false).await;
    for request in [
        call("ci.watch", fixture.args("unsupported")),
        call("ci.get", json!({"run_id": 42})),
        call("not-a-tool", json!({})),
    ] {
        assert!(timeout(BUDGET, session.client.call_tool_once(request))
            .await
            .unwrap()
            .is_err());
    }
    assert!(timeout(
        BUDGET,
        session.client.get_task(GetTaskParams::new("unknown-task"))
    )
    .await
    .unwrap()
    .is_err());
    // An ordinary MCP client can still use the ordinary tool.
    assert!(matches!(
        timeout(
            BUDGET,
            session
                .client
                .call_tool_once(call("ci.get", &fixture.resource))
        )
        .await
        .unwrap()
        .unwrap(),
        CallToolResponse::Complete(_)
    ));
    session.stop().await;
}
