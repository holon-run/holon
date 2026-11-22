//! Local fixture observer, not a general MCP launcher or a restart contract.
use std::io::{self, Write};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use holon_mcp_tasks_mvp::{CiStatus, Snapshot, WatchArgs, POLL_MS};
use rmcp::{
    model::*,
    service::{ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService},
};
use serde_json::{json, Value};
use tokio::{
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

type Client = RunningService<RoleClient, ClientConfig>;
const RPC_TIMEOUT: Duration = Duration::from_secs(1);
const CLEANUP_TIMEOUT: Duration = Duration::from_millis(500);

#[tokio::main]
async fn main() -> ExitCode {
    let (report, success) = match run().await {
        Ok(result) => result,
        Err(error) => {
            eprintln!("MCP observation failed: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = writeln!(io::stdout().lock(), "{report}") {
        eprintln!("cannot write observation result: {error}");
        return ExitCode::FAILURE;
    }
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn run() -> Result<(Value, bool)> {
    let argv: Vec<_> = std::env::args().skip(1).collect();
    ensure!(
        argv.len() == 4,
        "usage: holon-mcp-ci-watch <server-binary> <database-path> <snapshot-path> <watch-args-json>"
    );
    let args: WatchArgs = serde_json::from_str(&argv[3]).context("invalid watch arguments")?;
    ensure!(
        (1..=60_000).contains(&args.timeout_ms),
        "timeout_ms must be in 1..=60000"
    );
    // Resolve a supplied local executable, never a shell command or PATH plugin.
    let server = std::fs::canonicalize(&argv[0]).context("resolve local fixture executable")?;
    let mut child = Command::new(server)
        .args([&argv[1], &argv[2]])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .context("start local MCP fixture")?;
    let transport = child.stdout.take().zip(child.stdin.take());
    let mut client = None;
    let mut task_id = None;
    // One RPC grace period covers discovery/terminal delivery. Cleanup below
    // adds at most three 500 ms waits, also on timeout or protocol failure.
    let budget = Duration::from_millis(args.timeout_ms) + RPC_TIMEOUT;
    let observation = tokio::select! {
        result = timeout(budget, observe(transport, &mut client, &mut task_id, &args)) => {
            result.context("overall MCP observation deadline exceeded").and_then(|result| result)
        }
        status = child.wait() => {
            Err(match status {
                Ok(status) => anyhow!("fixture exited before observation completed: {status}"),
                Err(error) => anyhow!("cannot wait for fixture: {error}"),
            })
        }
    };
    // Closing the connection is not tasks/cancel and does not cancel remote CI.
    let cleanup_ok = match cleanup(&mut child, client).await {
        Ok(()) => true,
        Err(error) => {
            eprintln!("MCP cleanup failed: {error:#}");
            false
        }
    };
    let task = observation.with_context(|| {
        format!(
            "observe MCP task {}",
            task_id.as_deref().unwrap_or("<not-created>")
        )
    })?;
    let success = match ci_succeeded(&task, &args) {
        Ok(success) => success,
        Err(error) => {
            eprintln!("invalid CI task result: {error:#}");
            false
        }
    };
    let report = json!({
        "mcp_task_id": task.task.task_id,
        "task": task,
    });
    Ok((report, success && cleanup_ok))
}

async fn observe(
    transport: Option<(ChildStdout, ChildStdin)>,
    client_slot: &mut Option<Client>,
    task_id: &mut Option<String>,
    args: &WatchArgs,
) -> Result<DetailedTask> {
    let transport = transport.context("fixture stdio pipes unavailable")?;
    let capabilities = ClientCapabilities::builder().enable_tasks().build();
    *client_slot = Some(
        timeout(
            RPC_TIMEOUT,
            ClientConfig::new(
                capabilities,
                Implementation::new("holon-mcp-ci-watch", "0.1.0"),
            )
            .serve_with_lifecycle(
                transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            ),
        )
        .await
        .context("MCP discovery timed out")?
        .context("MCP discovery failed")?,
    );
    let client = client_slot.as_ref().context("MCP connection unavailable")?;
    let info = client
        .peer_info()
        .context("missing MCP server information")?;
    ensure!(
        info.protocol_version == ProtocolVersion::V_2026_07_28,
        "fixture did not negotiate MCP 2026-07-28"
    );
    ensure!(
        info.capabilities.supports_tasks(),
        "fixture does not advertise MCP Tasks"
    );
    let Value::Object(arguments) = serde_json::to_value(args)? else {
        return Err(anyhow!("watch arguments must be an object"));
    };
    let created = timeout(
        RPC_TIMEOUT,
        client.call_tool_once(CallToolRequestParams::new("ci.watch").with_arguments(arguments)),
    )
    .await
    .context("ci.watch RPC timed out; task creation may have committed")?
    .context("ci.watch failed; task creation may have committed")?;
    let CallToolResponse::Task(created) = created else {
        return Err(anyhow!("ci.watch did not return an MCP Task"));
    };
    ensure!(
        created.result_type == ResultType::TASK && !created.task.task_id.is_empty(),
        "ci.watch returned an invalid task handle"
    );
    *task_id = Some(created.task.task_id.clone());
    eprintln!("mcp_task_id={}", created.task.task_id);
    let mut task = created.task;
    loop {
        // Fetch even an initially terminal handle: tasks/get carries the result.
        if !task.status.is_terminal() {
            tokio::time::sleep(Duration::from_millis(
                task.poll_interval_ms.unwrap_or(POLL_MS).max(1),
            ))
            .await;
        }
        let detailed = timeout(
            RPC_TIMEOUT,
            client.get_task(GetTaskParams::new(task.task_id.clone())),
        )
        .await
        .context("tasks/get RPC timed out")?
        .context("tasks/get failed")?
        .task;
        ensure!(
            detailed.task.task_id == task.task_id,
            "tasks/get returned a different task ID"
        );
        if detailed.status().is_terminal() {
            return Ok(detailed);
        }
        task = detailed.task;
    }
}

fn ci_succeeded(task: &DetailedTask, args: &WatchArgs) -> Result<bool> {
    let TaskPayload::Completed { result } = &task.payload else {
        return Ok(false);
    };
    let result: CallToolResult =
        serde_json::from_value(Value::Object(result.clone())).context("invalid ci.watch result")?;
    if result.is_error == Some(true) {
        return Ok(false);
    }
    let snapshot: Snapshot = serde_json::from_value(
        result
            .structured_content
            .context("ci.watch result lacks structuredContent")?,
    )
    .context("invalid CI snapshot in ci.watch result")?;
    ensure!(
        snapshot.resource == args.resource && matches!(snapshot.status, CiStatus::Completed),
        "ci.watch result does not match the requested completed CI run"
    );
    ensure!(
        snapshot.conclusion.is_some(),
        "completed CI result lacks a conclusion"
    );
    Ok(snapshot.conclusion.as_deref() == Some("success"))
}

async fn cleanup(child: &mut Child, client: Option<Client>) -> Result<()> {
    let mut errors = Vec::new();
    if let Some(client) = client {
        match timeout(CLEANUP_TIMEOUT, client.cancel()).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => errors.push(format!("MCP connection cleanup failed: {error}")),
            Err(_) => errors.push("MCP connection cleanup timed out".to_owned()),
        }
    }
    match timeout(CLEANUP_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => {}
        Ok(Ok(status)) => errors.push(format!("fixture exited unsuccessfully: {status}")),
        Ok(Err(error)) => errors.push(format!("fixture wait failed: {error}")),
        Err(_) => {
            errors.push("fixture did not exit on EOF; forced termination required".to_owned());
            if let Err(error) = child.start_kill() {
                errors.push(format!("fixture kill failed: {error}"));
            }
            match timeout(CLEANUP_TIMEOUT, child.wait()).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => errors.push(format!("fixture reap failed: {error}")),
                Err(_) => errors.push("fixture reap timed out".to_owned()),
            }
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("; "));
    Ok(())
}
