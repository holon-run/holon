//! Compiled-binary CLI regressions for the `--detail full` deprecation (#5336).
//!
//! These tests exercise the real binary against an in-process runtime server
//! so stdout/stderr routing, the deprecation warning contract, permission
//! failures, and the 10-second compact-read budget are covered together.

mod support;

use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::{json, Value};
use support::{spawn_server, TestConfigBuilder};

/// Drop ambient `HOLON_*` variables inherited from the surrounding runtime.
///
/// The in-process server host reads the environment through
/// `AppConfig::load_with_home`; a Holon agent process running the test binary
/// otherwise leaks its own agent id and socket paths into the server config.
/// The CLI side is isolated per command; in CI these removals are no-ops.
fn isolate_operator_environment() {
    static ONCE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        for key in [
            "HOLON_AGENT_HOME",
            "HOLON_AGENT_ID",
            "HOLON_HOME",
            "HOLON_HTTP_ADDR",
            "HOLON_RUNTIME",
            "HOLON_SOCKET_PATH",
            "HOLON_CALLER_AGENT_ID",
            "HOLON_CALLER_AUTHORITY_CLASS",
            "HOLON_CALLER_SOURCE_TASK_ID",
            "HOLON_CALLER_SOURCE_TURN_ID",
            "HOLON_CALLER_SOURCE_WORK_ITEM_ID",
            "HOLON_CALLER_SOURCE_ACTIVATION_ID",
            "HOLON_CONTROL_TOKEN",
            "HOLON_CONTROL_AUTH_MODE",
        ] {
            std::env::remove_var(key);
        }
    });
}

fn holon_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_holon")
        .map(PathBuf::from)
        .or_else(|| option_env!("CARGO_BIN_EXE_holon").map(PathBuf::from))
        .expect("CARGO_BIN_EXE_holon should be set for integration tests")
}

fn cli_command(home: &tempfile::TempDir, addr: &str) -> Command {
    let mut command = Command::new(holon_bin());
    command
        .env("HOLON_HOME", home.path())
        .env("HOLON_AGENT_ID", "main")
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env("HOLON_HTTP_ADDR", addr)
        .env(
            "HOLON_SOCKET_PATH",
            home.path().join("run").join("missing.sock"),
        )
        .env_remove("HOLON_CALLER_AGENT_ID")
        .env_remove("HOLON_CALLER_SOURCE_TASK_ID")
        .env_remove("HOLON_CALLER_SOURCE_TURN_ID")
        .env_remove("HOLON_CALLER_SOURCE_WORK_ITEM_ID")
        .env_remove("HOLON_CALLER_SOURCE_ACTIVATION_ID")
        .env_remove("HOLON_CALLER_AUTHORITY_CLASS")
        .env_remove("HOLON_CONTROL_TOKEN")
        .env_remove("HOLON_CONTROL_AUTH_MODE")
        .env_remove("RUST_LOG");
    command
}

fn isolated_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("isolated HOLON_HOME");
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .expect("seed CLI home config");
    home
}

struct CliOutcome {
    stdout: String,
    stderr: String,
}

fn run_cli(home: &tempfile::TempDir, addr: &str, args: &[&str]) -> Result<CliOutcome> {
    let output = cli_command(home, addr)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("run holon {args:?}: {error}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.code(),
        Some(0),
        "holon {args:?} failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(CliOutcome { stdout, stderr })
}

fn server_address(base: &str) -> &str {
    base.trim_start_matches("http://")
}

/// Terminal queue history at the scale observed in the #5336 report:
/// dropped=86803, processed=16804, aborted=2459, quarantined=9.
fn insert_terminal_queue_history(
    host: &holon::host::RuntimeHost,
    agent_id: &str,
    dropped: usize,
    processed: usize,
    aborted: usize,
    quarantined: usize,
) -> Result<()> {
    let timestamp = "2026-12-14T00:00:00.000Z";
    host.runtime_db().transaction(|tx| {
        let mut statement = tx.prepare(
            "INSERT INTO queue_entries (
                message_id, agent_id, priority, status, created_at, updated_at, payload_json
            ) VALUES (?1, ?2, 'normal', ?3, ?4, ?4, ?5)",
        )?;
        let mut insert = |prefix: &str, status: &str, count: usize| -> Result<()> {
            for index in 0..count {
                let message_id = format!("deprecation-cli-{agent_id}-{prefix}-{index:06}");
                statement.execute(rusqlite::params![
                    message_id,
                    agent_id,
                    status,
                    timestamp,
                    format!(
                        "{{\"message_id\":\"{message_id}\",\"agent_id\":\"{agent_id}\",\
                         \"priority\":\"normal\",\"status\":\"{status}\",\
                         \"created_at\":\"{timestamp}\",\"updated_at\":\"{timestamp}\"}}"
                    ),
                ])?;
            }
            Ok(())
        };
        insert("dropped", "dropped", dropped)?;
        insert("processed", "processed", processed)?;
        insert("aborted", "aborted", aborted)?;
        insert("quarantined", "quarantined", quarantined)?;
        Ok(())
    })
}

fn assert_compact_status(value: &Value, agent_id: &str) {
    assert_eq!(value["identity"]["agent_id"], json!(agent_id));
    assert!(
        value["agent"]["status"].is_string(),
        "compact status required: {value}"
    );
    assert!(
        value.get("skills").is_none(),
        "compact output must omit full fields: {value}"
    );
    assert!(
        value.get("execution").is_none(),
        "compact output must omit full fields: {value}"
    );
}

fn judgment_fields(value: &Value) -> (Value, Value, Value) {
    (
        value["agent"]["status"].clone(),
        value["agent"]["pending"].clone(),
        value["agent"]["current_run_id"].clone(),
    )
}

fn compact_keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .map(|fields| fields.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

async fn warm_up_server(base: &str) -> Result<()> {
    let client = reqwest::Client::new();
    let response =
        support::get_ready_observer_response(&client, format!("{base}/api/agents/default/status"))
            .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_status_detail_full_warns_on_stderr_and_keeps_json_stdout() -> Result<()> {
    isolate_operator_environment();
    let (host, base, server) = spawn_server().await?;
    warm_up_server(&base).await?;
    let home = isolated_home();

    let outcome = run_cli(
        &home,
        server_address(&base),
        &["agent", "status", "default", "--detail", "full"],
    )?;
    assert!(
        outcome.stderr.contains("deprecated") && outcome.stderr.contains("#5336"),
        "stderr should carry the migration warning, got: {}",
        outcome.stderr
    );
    let full: Value = serde_json::from_str(&outcome.stdout)?;
    assert!(
        full["skills"].is_object(),
        "full stdout must keep the AgentSummary structure"
    );
    assert!(
        full["execution"].is_object(),
        "full stdout must keep the AgentSummary structure"
    );
    assert_eq!(full["identity"]["agent_id"], json!("default"));

    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_get_detail_full_warns_on_stderr_and_keeps_json_stdout() -> Result<()> {
    isolate_operator_environment();
    let (host, base, server) = spawn_server().await?;
    warm_up_server(&base).await?;
    let home = isolated_home();

    let outcome = run_cli(
        &home,
        server_address(&base),
        &["agent", "get", "default", "--detail", "full"],
    )?;
    assert!(
        outcome.stderr.contains("deprecated") && outcome.stderr.contains("#5336"),
        "stderr should carry the migration warning, got: {}",
        outcome.stderr
    );
    let full: Value = serde_json::from_str(&outcome.stdout)?;
    assert!(full["skills"].is_object());
    assert!(full["execution"].is_object());

    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_status_default_output_is_compact_and_silent() -> Result<()> {
    isolate_operator_environment();
    let (host, base, server) = spawn_server().await?;
    warm_up_server(&base).await?;
    let home = isolated_home();

    let outcome = run_cli(
        &home,
        server_address(&base),
        &["agent", "status", "default"],
    )?;
    assert!(
        !outcome.stderr.contains("deprecated"),
        "default compact read must not warn: {}",
        outcome.stderr
    );
    let compact: Value = serde_json::from_str(&outcome.stdout)?;
    assert_compact_status(&compact, "default");

    server.abort();
    host.shutdown().await?;
    Ok(())
}

/// #5336 acceptance: with terminal history at the same scale as the issue
/// report (86803 dropped / 16804 processed / 2459 aborted / 9 quarantined)
/// and an unchanged current state, the local compact CLI prints its complete
/// output and exits successfully within 10 seconds, for both the unloaded
/// and the loaded projection path. The same agent is read before the history
/// is inserted as the normal-scale control.
#[tokio::test(flavor = "multi_thread")]
async fn compact_agent_status_cli_exits_within_10s_with_issue_scale_history() -> Result<()> {
    isolate_operator_environment();
    let (host, base, server) = spawn_server().await?;
    let agent_id = host.ensure_default_agent_identity()?.agent_id;
    assert_eq!(agent_id, "default");
    warm_up_server(&base).await?;
    let home = isolated_home();
    let addr = server_address(&base).to_string();
    let status_args = vec!["agent", "status", &agent_id];

    // Normal-scale control: same agent and current state, tiny history.
    let normal_started = Instant::now();
    let normal = run_cli(&home, &addr, &status_args)?;
    let normal_elapsed = normal_started.elapsed();
    let normal_value: Value = serde_json::from_str(&normal.stdout)?;
    assert_compact_status(&normal_value, &agent_id);

    // Issue-scale terminal history with the current state untouched.
    insert_terminal_queue_history(&host, &agent_id, 86_803, 16_804, 2_459, 9)?;

    // Unloaded (cold) read.
    let large_started = Instant::now();
    let large = run_cli(&home, &addr, &status_args)?;
    let large_elapsed = large_started.elapsed();
    assert!(
        large_elapsed < Duration::from_secs(10),
        "compact CLI status for issue-scale history took {large_elapsed:?}"
    );
    let large_value: Value = serde_json::from_str(&large.stdout)?;
    assert_compact_status(&large_value, &agent_id);
    assert_eq!(
        judgment_fields(&normal_value),
        judgment_fields(&large_value),
        "same current state must produce the same compact judgment fields"
    );
    assert_eq!(
        compact_keys(&normal_value),
        compact_keys(&large_value),
        "issue-scale history must not change the compact shape"
    );
    assert!(
        large_elapsed < normal_elapsed + Duration::from_secs(5),
        "issue-scale history must not introduce full history reads: \
         {large_elapsed:?} vs {normal_elapsed:?}"
    );

    // Loaded read: same issue-scale agent, now resident.
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    let loaded_started = Instant::now();
    let loaded = run_cli(&home, &addr, &status_args)?;
    let loaded_elapsed = loaded_started.elapsed();
    assert!(
        loaded_elapsed < Duration::from_secs(10),
        "loaded compact CLI status for issue-scale history took {loaded_elapsed:?}"
    );
    let loaded_value: Value = serde_json::from_str(&loaded.stdout)?;
    assert_compact_status(&loaded_value, &agent_id);
    assert_eq!(
        compact_keys(&normal_value),
        compact_keys(&loaded_value),
        "loading the agent must not change the compact shape"
    );
    drop(runtime);

    server.abort();
    host.shutdown().await?;
    Ok(())
}

/// The deprecation must not weaken authorization: a CLI call with a wrong
/// control token fails without producing a success payload.
#[tokio::test(flavor = "multi_thread")]
async fn agent_status_with_wrong_control_token_fails() -> Result<()> {
    isolate_operator_environment();
    let config = TestConfigBuilder::new()
        .with_control_auth_mode(holon::config::ControlAuthMode::Required)
        .with_control_token("secret")
        .build_retained();
    let (host, base, server) = support::spawn_server_with_config(config).await?;
    let home = isolated_home();

    for detail in [None, Some("full"), Some("compact")] {
        let mut command = cli_command(&home, server_address(&base));
        command.env("HOLON_CONTROL_TOKEN", "wrong-token");
        let mut args = vec!["agent", "status", "default"];
        if let Some(detail) = detail {
            args.push("--detail");
            args.push(detail);
        }
        let output = command
            .args(&args)
            .output()
            .expect("run holon agent status with a wrong token");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_ne!(
            output.status.code(),
            Some(0),
            "holon {args:?} should fail with a wrong control token\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            format!("{stdout}{stderr}").contains("401"),
            "the failure should surface the unauthorized status for {args:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    server.abort();
    host.shutdown().await?;
    Ok(())
}
