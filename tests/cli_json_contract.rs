//! CLI JSON output contract tests.
//!
//! These tests lock the initial stable-candidate script-facing JSON surfaces.
//! They intentionally exercise the compiled binary so stdout/stderr routing,
//! pretty-printing, and persisted config paths are covered together.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    sync::{mpsc, Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

#[path = "support/cli_config_home_isolation.rs"]
mod config_home_isolation;

fn holon_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_holon")
        .map(PathBuf::from)
        .or_else(|| option_env!("CARGO_BIN_EXE_holon").map(PathBuf::from))
        .expect("CARGO_BIN_EXE_holon should be set for integration tests")
}

fn apply_isolated_holon_base_env(command: &mut Command, home: &tempfile::TempDir) {
    command
        .env("HOLON_HOME", home.path())
        .env("HOLON_AGENT_ID", "main")
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env("HOLON_HTTP_ADDR", "127.0.0.1:9")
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
}

fn isolated_holon_command(home: &tempfile::TempDir) -> Command {
    let mut command = Command::new(holon_bin());
    apply_isolated_holon_base_env(&mut command, home);
    command
}

/// Hermetic, offline CLI/serve command builder scoped strictly to tests that
/// must isolate inherited host credentials, fallback providers, and outbound
/// network access without changing default behavior for other CLI contract tests.
fn isolated_offline_holon_command(home: &tempfile::TempDir, model_base_url: &str) -> Command {
    let user_home = home.path().join("offline-user-home");
    let codex_home = home.path().join("offline-codex-home");
    std::fs::create_dir_all(&user_home).expect("create isolated offline HOME");
    std::fs::create_dir_all(&codex_home).expect("create isolated offline CODEX_HOME");

    let mut command = Command::new(holon_bin());
    command.env_clear();
    for preserved in [
        "PATH",
        "TMPDIR",
        "TMP",
        "TEMP",
        "SYSTEMROOT",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "LLVM_PROFILE_FILE",
        "CARGO_LLVM_COV",
        "CARGO_LLVM_COV_TARGET_DIR",
    ] {
        if let Some(value) = std::env::var_os(preserved) {
            command.env(preserved, value);
        }
    }
    apply_isolated_holon_base_env(&mut command, home);
    command
        .env("HOME", &user_home)
        .env("USERPROFILE", &user_home)
        .env("CODEX_HOME", &codex_home)
        .env("OPENAI_API_KEY", "test-offline-local-key")
        .env("HOLON_OPENAI_BASE_URL", model_base_url)
        .env("OPENAI_BASE_URL", model_base_url)
        .env("HOLON_DISABLE_PROVIDER_FALLBACK", "true")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost");
    command
}

#[derive(Default)]
struct LiveStderrState {
    lines: Vec<String>,
    closed: bool,
}

#[derive(Default)]
struct LiveStderrCapture {
    state: Mutex<LiveStderrState>,
    updated: Condvar,
}

impl LiveStderrCapture {
    fn push_line(&self, line: String) {
        if let Ok(mut state) = self.state.lock() {
            state.lines.push(line);
            self.updated.notify_all();
        }
    }

    fn mark_closed(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            self.updated.notify_all();
        }
    }

    fn snapshot_text(&self) -> String {
        match self.state.lock() {
            Ok(state) if !state.lines.is_empty() => {
                let mut text = state.lines.join("\n");
                text.push('\n');
                text
            }
            Ok(_) => String::new(),
            Err(error) => format!("stderr capture unavailable: {error}"),
        }
    }

    fn find_correlated_http_5xx(
        &self,
        expected_request_id: &str,
        timeout: Duration,
    ) -> Option<BTreeMap<&'static str, String>> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.state.lock().ok()?;
        loop {
            if let Some(matched) = guard
                .lines
                .iter()
                .filter_map(|line| parse_sanitized_http_5xx_line(line))
                .find(|fields| {
                    fields.get("request_id").map(String::as_str) == Some(expected_request_id)
                })
            {
                return Some(matched);
            }
            if guard.closed {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (next_guard, _) = self.updated.wait_timeout(guard, remaining).ok()?;
            guard = next_guard;
        }
    }
}

fn strip_ansi_csi(raw: &str) -> String {
    let mut clean = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        clean.push(ch);
    }
    clean
}

fn sanitize_test_evidence_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn sanitize_test_route_template(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    match trimmed {
        "/api/control/agents/{agent_id}"
        | "/api/control/agents/{agent_id}/detail"
        | "<unmatched>" => Some(trimmed.to_owned()),
        _ => None,
    }
}

/// Extract only allowlisted structured scalar fields from a `holon::http`
/// `HTTP 5xx response` log line, ignoring background coordinator warnings,
/// non-HTTP logs, raw messages, paths, SQL, and credentials.
fn parse_sanitized_http_5xx_line(raw_line: &str) -> Option<BTreeMap<&'static str, String>> {
    let clean = strip_ansi_csi(raw_line);
    if !clean.contains("HTTP 5xx response") {
        return None;
    }
    let mut extracted = BTreeMap::new();
    for token in clean.split_whitespace() {
        let Some((key, raw_val)) = token.split_once('=') else {
            continue;
        };
        let allowlisted: Option<(&'static str, Option<String>)> = match key {
            "request_id" => Some(("request_id", sanitize_test_evidence_token(raw_val))),
            "method" => Some(("method", sanitize_test_evidence_token(raw_val))),
            "route" => Some(("route", sanitize_test_route_template(raw_val))),
            "status" => Some(("status", sanitize_test_evidence_token(raw_val))),
            "stage" => Some(("stage", sanitize_test_evidence_token(raw_val))),
            "domain" => Some(("domain", sanitize_test_evidence_token(raw_val))),
            "reason_code" => Some(("reason_code", sanitize_test_evidence_token(raw_val))),
            "retryable" => Some(("retryable", sanitize_test_evidence_token(raw_val))),
            "commit_state" => Some(("commit_state", sanitize_test_evidence_token(raw_val))),
            "agent_id" => Some(("agent_id", sanitize_test_evidence_token(raw_val))),
            "identity_incarnation" => Some((
                "identity_incarnation",
                sanitize_test_evidence_token(raw_val),
            )),
            _ => None,
        };
        if let Some((canonical_key, Some(clean_val))) = allowlisted {
            extracted.insert(canonical_key, clean_val);
        }
    }
    extracted.contains_key("request_id").then_some(extracted)
}

struct ServeChild {
    child: Child,
    stderr: Arc<LiveStderrCapture>,
}

impl ServeChild {
    fn diagnostics(&mut self) -> String {
        let status = self.child.try_wait();
        let stderr = self.stderr.snapshot_text();
        format!("child status: {status:?}\nstderr:\n{stderr}")
    }
}

impl Drop for ServeChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Serialize tests that spawn `holon serve`: concurrent instrumented servers
/// (for example under llvm-cov) compete for CPU on CI runners and can exceed
/// the startup deadline even though a single server starts well within it.
fn serve_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn spawn_local_serve(home: &tempfile::TempDir) -> (ServeChild, String) {
    let mut command = isolated_holon_command(home);
    command.args(["serve", "--listen", "127.0.0.1:0"]);
    spawn_serve_command(command)
}

fn spawn_local_serve_with_env(
    home: &tempfile::TempDir,
    envs: &[(&str, &str)],
) -> (ServeChild, String) {
    let mut command = isolated_holon_command(home);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.args(["serve", "--listen", "127.0.0.1:0"]);
    spawn_serve_command(command)
}

fn forward_serve_stdout(reader: impl BufRead, line_tx: mpsc::Sender<std::io::Result<String>>) {
    for line in reader.lines() {
        // Keep the pipe open after the startup receiver has its listener address.
        let _ = line_tx.send(line);
    }
}

/// Fetch `GET /agents/{agent_id}/status?detail=full` from a spawned serve.
///
/// The full-status read can transiently answer a retryable 503 (for example
/// storage busy while the serve runtime settles) even though narrower read
/// paths already succeed. Retry that bounded window and assert the response
/// shape so an error envelope is never compared as a `.model`-carrying
/// summary.
fn fetch_full_agent_status_with_retry(addr: &str, agent_id: &str) -> Value {
    let url = format!("http://{addr}/api/agents/{agent_id}/status?detail=full");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut last_transient_body = String::from("none");
    loop {
        let response = reqwest::blocking::Client::new()
            .get(&url)
            .send()
            .expect("fetch full agent status");
        let status = response.status();
        let body = response.text().expect("read full agent status body");
        if status.as_u16() == 503 {
            assert!(
                Instant::now() < deadline,
                "full agent status stayed transiently unavailable until the deadline; \
                 last 503 body: {last_transient_body}"
            );
            last_transient_body = body;
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        assert_eq!(
            status,
            reqwest::StatusCode::OK,
            "full agent status should be 200, body: {body}"
        );
        let summary: Value = serde_json::from_str(&body).expect("decode full agent status");
        assert!(
            summary["identity"]["agent_id"].is_string(),
            "full agent status should carry identity.agent_id, got: {summary}"
        );
        return summary;
    }
}

/// Wait until the spawned `holon serve` reports `healthy: true`.
///
/// #4713: the listen-first startup order binds the HTTP listener before
/// startup recovery finishes, so the `Holon listening on ...` stdout line no
/// longer implies a ready control plane. Business routes only answer after
/// the full router replaces the startup probe router, so readiness for CLI
/// commands means the unauthenticated `/health` probe reports
/// `healthy == true` (the same criterion `daemon_provider_recovery` uses).
fn wait_for_serve_ready(serve: &mut ServeChild, addr: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut last_body = String::from("no /health response");
    loop {
        if let Some(status) = serve.child.try_wait().expect("poll holon serve") {
            panic!(
                "holon serve exited before becoming healthy: {status}\n{}",
                serve.diagnostics()
            );
        }
        if let Ok(body) = reqwest::blocking::Client::new()
            .get(format!("http://{addr}/health"))
            .send()
            .and_then(|response| response.text())
        {
            if let Ok(health) = serde_json::from_str::<Value>(&body) {
                if health["healthy"] == true {
                    return;
                }
            }
            last_body = body;
        }
        assert!(
            Instant::now() < deadline,
            "holon serve did not become healthy within 60s; last /health body: {last_body}\n{}",
            serve.diagnostics()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn spawn_serve_command(mut command: Command) -> (ServeChild, String) {
    let mut child = command
        .env("HOLON_PRE_SERVER_RUNTIME_PREPARED", "1")
        .env("OPENAI_API_KEY", "test-openai-api-key")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn holon serve");
    let stdout = child.stdout.take().expect("serve stdout should be piped");
    let stderr = child.stderr.take().expect("serve stderr should be piped");
    let (line_tx, line_rx) = mpsc::channel();
    thread::spawn(move || {
        forward_serve_stdout(BufReader::new(stdout), line_tx);
    });
    let stderr_capture = Arc::new(LiveStderrCapture::default());
    let stderr_writer = Arc::clone(&stderr_capture);
    thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            match line {
                Ok(line) => stderr_writer.push_line(line),
                Err(error) => {
                    stderr_writer.push_line(format!("failed to read serve stderr: {error}"));
                    break;
                }
            }
        }
        stderr_writer.mark_closed();
    });
    let mut serve = ServeChild {
        child,
        stderr: stderr_capture,
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut addr = None;
    while Instant::now() < deadline {
        if let Some(status) = serve.child.try_wait().expect("poll holon serve") {
            panic!(
                "holon serve exited before printing listening address: {status}\n{}",
                serve.diagnostics()
            );
        }
        match line_rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Ok(line)) => {
                if line.starts_with("Holon listening on ") {
                    addr = Some(
                        line.trim()
                            .trim_start_matches("Holon listening on ")
                            .to_string(),
                    );
                }
                if line.starts_with("Holon listening on ") && addr.is_some() {
                    let Some(addr) = addr.clone() else {
                        unreachable!("addr should be set")
                    };
                    // #4713: the listener binds before startup recovery
                    // finishes, so wait for `healthy: true` before handing
                    // the address to the caller's commands.
                    wait_for_serve_ready(&mut serve, &addr);
                    return (serve, addr);
                }
            }
            Ok(Err(error)) => panic!("read serve stdout: {error}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!(
                    "holon serve stdout closed before listening address was printed\n{}",
                    serve.diagnostics()
                )
            }
        };
    }
    let _ = serve.child.kill();
    panic!(
        "timed out waiting for holon serve to print listening address\n{}",
        serve.diagnostics()
    );
}

#[cfg(unix)]
#[test]
fn tailscale_serve_reenable_uses_bound_loopback_for_each_primary() {
    use std::{net::UdpSocket, os::unix::fs::PermissionsExt};

    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut primaries = vec!["127.0.0.1".to_owned(), "0.0.0.0".to_owned()];
    let route = UdpSocket::bind("0.0.0.0:0").unwrap();
    if route.connect("192.0.2.1:9").is_ok() {
        let ip = route.local_addr().unwrap().ip();
        if !ip.is_loopback() && !ip.is_unspecified() {
            primaries.push(ip.to_string());
        }
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let stub_dir = tempfile::tempdir().unwrap();
    let stub = stub_dir.path().join("tailscale");
    std::fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
case "$*" in
  "status --json")
    printf '%s\n' '{"BackendState":"Running","Self":{"DNSName":"test.example.ts.net."}}' ;;
  "serve status --json")
    if [ -f "$TAILSCALE_TEST_HOME/serve.json" ]; then
      cat "$TAILSCALE_TEST_HOME/serve.json"
    else
      printf '%s\n' '{}'
    fi ;;
  "serve --https=443 --set-path=/ off")
    printf '%s\n' '{}' > "$TAILSCALE_TEST_HOME/serve.json"
    printf '%s\n' "$*" >> "$TAILSCALE_TEST_HOME/commands" ;;
  "serve --bg --https=443 --set-path=/"*)
    printf '{"Web":{"test.example.ts.net:443":{"Handlers":{"/":{"Proxy":"%s"}}}}}\n' "$5" > "$TAILSCALE_TEST_HOME/serve.json"
    printf '%s\n' "$*" >> "$TAILSCALE_TEST_HOME/commands" ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    for primary in primaries {
        let home = tempfile::tempdir().unwrap();
        let listen = format!("{primary}:0");
        let mut command = isolated_holon_command(&home);
        command
            .args(["serve", "--listen", &listen])
            .env("HOLON_CONTROL_AUTH_MODE", "required")
            .env("HOLON_CONTROL_TOKEN", "serve-test-token")
            .env("TAILSCALE_BINARY_PATH", &stub)
            .env("TAILSCALE_TEST_HOME", home.path())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    stub_dir.path().display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        let (mut serve, address) = spawn_serve_command(command);
        let port = address.parse::<std::net::SocketAddr>().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let endpoint = format!("{base}/api/control/network/tailscale/serve");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if serve.child.try_wait().expect("poll holon serve").is_some() {
                panic!(
                    "daemon exited before becoming healthy: primary={listen}, bound={address}\n{}",
                    serve.diagnostics()
                );
            }
            match client.get(&endpoint).send() {
                Ok(response) if response.status() == 401 => break,
                _ if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                result => panic!(
                    "daemon did not become healthy: primary={listen}, bound={address}, result={result:?}\n{}",
                    serve.diagnostics()
                ),
            }
        }
        assert_eq!(
            client
                .post(format!("{endpoint}/enable"))
                .send()
                .unwrap()
                .status(),
            401
        );
        assert!(!home.path().join("commands").exists());
        for enabled in [true, false, true] {
            let action = if enabled { "enable" } else { "disable" };
            let response = client
                .post(format!("{endpoint}/{action}"))
                .bearer_auth("serve-test-token")
                // The mutation invokes the CLI to inspect, apply, and verify the rule.
                .timeout(Duration::from_secs(30))
                .send()
                .unwrap_or_else(|error| panic!("{primary}: {action}: {error:?}"));
            assert_eq!(response.status(), 200, "{primary}: {action}");
            let status: Value = response.json().unwrap();
            assert_eq!(status["desired_enabled"], enabled);
            assert_eq!(status["serving"], enabled);
            assert_eq!(status["conflict"], false);
        }
        let commands = std::fs::read_to_string(home.path().join("commands")).unwrap();
        assert_eq!(
            commands.lines().collect::<Vec<_>>(),
            vec![
                format!("serve --bg --https=443 --set-path=/ {base}"),
                "serve --https=443 --set-path=/ off".to_owned(),
                format!("serve --bg --https=443 --set-path=/ {base}"),
            ]
        );
        let stored: Value =
            serde_json::from_slice(&std::fs::read(home.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(stored["tailscale_serve_desired_enabled"], true);
    }
}

fn run_json(home: &tempfile::TempDir, args: &[&str]) -> Value {
    let output = isolated_holon_command(home)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("run holon {args:?}: {error}"));
    assert_success(output, args)
}

fn run_json_with_env(home: &tempfile::TempDir, args: &[&str], envs: &[(&str, &str)]) -> Value {
    let mut command = isolated_holon_command(home);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("run holon {args:?}: {error}"));
    assert_success(output, args)
}

fn assert_success(output: Output, args: &[&str]) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.code(),
        Some(0),
        "holon {args:?} failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.is_empty(), "stderr should stay empty: {stderr}");
    serde_json::from_str(&stdout)
        .unwrap_or_else(|error| panic!("stdout should be JSON for {args:?}: {error}\n{stdout}"))
}

/// `runtime_db_busy` is a retryable transient publication condition; retry the
/// read for a bounded wall-clock window so a parallel-load busy window does not
/// flake the test. The deadline matches the other daemon-readiness retries in
/// this file instead of assuming a fixed attempt latency.
fn run_json_with_env_retrying_busy(
    home: &tempfile::TempDir,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Value {
    const BUSY_DEADLINE: Duration = Duration::from_secs(30);
    let deadline = Instant::now() + BUSY_DEADLINE;
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        let mut command = isolated_holon_command(home);
        for (key, value) in envs {
            command.env(key, value);
        }
        let output = command
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("run holon {args:?}: {error}"));
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if stderr.contains("runtime_db_busy") {
            if Instant::now() >= deadline {
                panic!(
                    "holon {args:?} stayed runtime_db_busy for {BUSY_DEADLINE:?} \
                     ({attempts} attempts); last stderr:\n{stderr}"
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }
        return assert_success(output, args);
    }
}

fn run_json_with_stderr(home: &tempfile::TempDir, args: &[&str]) -> (Value, String) {
    let output = isolated_holon_command(home)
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
    let value = serde_json::from_str(&stdout)
        .unwrap_or_else(|error| panic!("stdout should be JSON for {args:?}: {error}\n{stdout}"));
    (value, stderr)
}

fn run_failure_with_env(
    home: &tempfile::TempDir,
    args: &[&str],
    envs: &[(&str, &str)],
) -> (String, String) {
    let mut command = isolated_holon_command(home);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("run holon {args:?}: {error}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.code(),
        Some(1),
        "holon {args:?} should fail\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    (stdout, stderr)
}

#[test]
fn config_schema_json_entries_keep_stable_shape() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let value = run_json(&home, &["config", "schema"]);
    let entries = value.as_array().expect("schema output should be an array");
    assert!(
        entries.len() >= 40,
        "schema should expose the known config surface, got {} entries",
        entries.len()
    );

    let allowed_entry_keys =
        BTreeSet::from(["allowed_values", "default", "description", "key", "kind"]);
    let mut keys = BTreeSet::new();
    for entry in entries {
        let object = entry.as_object().expect("schema entry should be an object");
        for key in object.keys() {
            assert!(
                allowed_entry_keys.contains(key.as_str()),
                "unexpected config schema field {key:?} in {entry}"
            );
        }
        assert!(
            object
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty()),
            "schema entry should include a non-empty key: {entry}"
        );
        assert!(
            object
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty()),
            "schema entry should include a non-empty kind: {entry}"
        );
        assert!(
            object
                .get("description")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty()),
            "schema entry should include a non-empty description: {entry}"
        );
        assert!(
            object.contains_key("default"),
            "schema entry should include default: {entry}"
        );
        keys.insert(object["key"].as_str().unwrap().to_string());
    }

    for expected in [
        "model.default",
        "model.fallbacks",
        "runtime.max_output_tokens",
        "tui.alternate_screen",
        "web.fetch.enabled",
        "web.search.provider",
    ] {
        assert!(
            keys.contains(expected),
            "schema output should include stable config key {expected}"
        );
    }
}

#[test]
fn config_web_providers_json_lists_search_and_fetch_routes() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let value = run_json(&home, &["config", "web-providers"]);
    assert_eq!(value["search_enabled"], json!(true));
    assert_eq!(value["fetch_enabled"], json!(true));
    let search_providers = value["search_providers"]
        .as_array()
        .expect("search_providers array");
    assert!(search_providers
        .iter()
        .any(|entry| { entry["provider_id"] == "duckduckgo" && entry["source"] == "builtin" }));
    let fetch_providers = value["fetch_providers"]
        .as_array()
        .expect("fetch_providers array");
    assert!(fetch_providers
        .iter()
        .any(|entry| { entry["provider_id"].is_null() && entry["kind"] == "local_http" }));
}

#[test]
fn config_provider_headers_updates_preserve_provider_fields_and_redact_values() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.json");
    let provider = json!({
        "transport": "openai_responses",
        "base_url": "https://proxy.example.invalid/v1",
        "auth": {"source":"env", "kind":"api_key", "env":"PROXY_API_KEY"},
        "reasoning_effort": "medium",
        "cache_capabilities": {"cache_control":false},
        "headers": {"x-existing":"keep"},
        "endpoints": {
            "coding": {
                "transport":"openai_chat_completions",
                "base_url":"https://coding.example.invalid/v1",
                "auth":{"source":"none", "kind":"none"},
                "headers":{"x-existing":"endpoint"}
            },
            "other": {"base_url":"https://other.example.invalid/v1"}
        },
        "plans": {"coding":{"endpoint":"coding"}}
    });
    let unrelated = json!({
        "transport":"anthropic_messages",
        "base_url":"https://unrelated.example.invalid",
        "auth":{"source":"none","kind":"none"},
        "headers":{"x-unrelated":"do-not-forward"}
    });
    std::fs::write(
        &path,
        json!({"providers":{"proxy":provider.clone(), "unrelated":unrelated.clone()}}).to_string(),
    )
    .unwrap();
    let secret = "random-secret-like-cli-header-value";
    let assignment = format!("X-Trace={secret}=suffix");
    let (output, stderr) = run_json_with_stderr(
        &home,
        &[
            "config",
            "providers",
            "headers",
            "set",
            "proxy",
            "--header",
            &assignment,
            "--header",
            "X-Empty=",
        ],
    );
    assert_eq!(
        output,
        json!({
            "applied_via":"offline_store",
            "provider":"proxy",
            "endpoint":null,
            "header_names":["x-empty","x-trace"],
            "status":"set"
        })
    );
    assert!(!output.to_string().contains(secret));
    assert!(!stderr.contains(secret));
    let stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["providers"]["unrelated"], unrelated);
    assert_eq!(
        stored["providers"]["proxy"]["headers"]["x-trace"],
        format!("{secret}=suffix")
    );
    assert_eq!(stored["providers"]["proxy"]["headers"]["x-empty"], "");
    let mut retained = stored["providers"]["proxy"].clone();
    retained["headers"] = provider["headers"].clone();
    assert_eq!(retained, provider);

    run_json(
        &home,
        &[
            "config",
            "providers",
            "headers",
            "unset",
            "proxy",
            "--endpoint",
            "coding",
            "--name",
            "X-Existing",
        ],
    );
    let stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut retained = stored["providers"]["proxy"].clone();
    assert!(retained["endpoints"]["coding"].get("headers").is_none());
    retained["headers"] = provider["headers"].clone();
    retained["endpoints"]["coding"]["headers"] = provider["endpoints"]["coding"]["headers"].clone();
    assert_eq!(retained, provider);
}

#[test]
fn config_provider_headers_serialize_with_other_config_writers() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.json");
    let provider = json!({
        "transport":"openai_chat_completions",
        "base_url":"https://proxy.example.invalid/v1",
        "auth":{"source":"none","kind":"none"},
        "headers":{"x-remove":"old"},
        "endpoints":{"coding":{"base_url":"https://coding.example.invalid/v1"}}
    });
    std::fs::write(
        &path,
        json!({"providers":{"alpha":provider,"beta":provider,"obsolete":provider}}).to_string(),
    )
    .unwrap();
    let transaction = holon::config::PersistedConfigTransaction::begin(&path).unwrap();
    let commands: &[&[&str]] = &[
        &[
            "config",
            "providers",
            "headers",
            "set",
            "alpha",
            "--header",
            "X-First=one",
        ],
        &[
            "config",
            "providers",
            "headers",
            "set",
            "beta",
            "--header",
            "X-Second=two",
        ],
        &[
            "config",
            "providers",
            "headers",
            "set",
            "alpha",
            "--endpoint",
            "coding",
            "--header",
            "X-Endpoint=three",
        ],
        &[
            "config",
            "providers",
            "headers",
            "unset",
            "alpha",
            "--name",
            "X-Remove",
        ],
        &["config", "set", "web.fetch.enabled", "false"],
        &["config", "providers", "remove", "obsolete"],
    ];
    let mut children = commands
        .iter()
        .map(|args| {
            isolated_holon_command(&home)
                .args(*args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect::<Vec<_>>();
    thread::sleep(Duration::from_millis(200));
    let completed_before_unlock = children
        .iter_mut()
        .any(|child| child.try_wait().unwrap().is_some());
    let mut config = transaction.load().unwrap();
    config.vision.default = Some("openai/gpt-5.4".into());
    transaction.save(&config).unwrap();
    drop(transaction);
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap();
    }
    assert!(
        !completed_before_unlock,
        "config writers must wait for the transaction"
    );
    let stored: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(stored["providers"]["alpha"]["headers"]["x-first"], "one");
    assert!(stored["providers"]["alpha"]["headers"]
        .get("x-remove")
        .is_none());
    assert_eq!(stored["providers"]["beta"]["headers"]["x-second"], "two");
    assert_eq!(
        stored["providers"]["alpha"]["endpoints"]["coding"]["headers"]["x-endpoint"],
        "three"
    );
    assert_eq!(stored["web"]["fetch"]["enabled"], false);
    assert_eq!(stored["vision"]["default"], "openai/gpt-5.4");
    assert!(stored["providers"].get("obsolete").is_none());
}

#[test]
fn config_provider_headers_reject_invalid_batches_without_writing() {
    let home = tempfile::tempdir().unwrap();
    run_json(
        &home,
        &[
            "config",
            "providers",
            "set",
            "proxy",
            "--transport",
            "openai_responses",
            "--base-url",
            "https://proxy.example.invalid/v1",
        ],
    );
    let path = home.path().join("config.json");
    let before = std::fs::read(&path).unwrap();
    let secret = "random-secret-like-rejected-header-value";
    let reserved = format!("Authorization={secret}");
    let injected = format!("X-Injected={secret}\r\nother: injected");
    let too_large = format!("X-Large={secret}{}", "v".repeat(4097));
    for extra in [
        vec!["--header", "x-valid=valid", "--header", reserved.as_str()],
        vec!["--header", "X-Duplicate=one", "--header", "x-duplicate=two"],
        vec!["--header", injected.as_str()],
        vec!["--header", too_large.as_str()],
        vec!["--header", "missing-delimiter"],
        vec!["--endpoint", "missing", "--header", "x-valid=valid"],
        vec![
            "--endpoint",
            "invalid@endpoint",
            "--header",
            "x-valid=valid",
        ],
    ] {
        let mut args = vec!["config", "providers", "headers", "set", "proxy"];
        args.extend(extra);
        let (stdout, stderr) = run_failure_with_env(&home, &args, &[]);
        assert!(stdout.is_empty());
        assert!(!stderr.contains(secret));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    for args in [
        vec![
            "config",
            "providers",
            "headers",
            "unset",
            "proxy",
            "--name",
            "X-One",
            "--name",
            "x-one",
        ],
        vec![
            "config",
            "providers",
            "headers",
            "set",
            "missing",
            "--header",
            "x-one=value",
        ],
        vec![
            "config",
            "providers",
            "headers",
            "set",
            "opencode-go",
            "--header",
            "x-opencode-session=not-allowed",
        ],
    ] {
        let (stdout, _) = run_failure_with_env(&home, &args, &[]);
        assert!(stdout.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn config_provider_headers_materialize_builtin_auth_and_only_return_names() {
    let home = tempfile::tempdir().unwrap();
    run_json(
        &home,
        &[
            "config",
            "providers",
            "headers",
            "set",
            "openai",
            "--header",
            "User-Agent=non-sensitive-custom-client",
        ],
    );
    let path = home.path().join("config.json");
    let stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["providers"]["openai"]["auth"]["source"], "env");
    assert_eq!(stored["providers"]["openai"]["auth"]["kind"], "api_key");
    assert_eq!(
        stored["providers"]["openai"]["auth"]["env"],
        "OPENAI_API_KEY"
    );
    let view = run_json(&home, &["config", "providers", "get", "openai"]);
    assert_eq!(view["header_names"], json!(["user-agent"]));
    assert!(!view.to_string().contains("non-sensitive-custom-client"));
}

#[test]
fn config_provider_remove_json_contract_is_stable() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");

    let missing = run_json(&home, &["config", "providers", "remove", "script-test"]);
    assert_eq!(
        missing,
        json!({
            "applied_via": "offline_store",
            "provider": "script-test",
            "status": "not_configured"
        })
    );

    let _set = run_json(
        &home,
        &[
            "config",
            "providers",
            "set",
            "script-test",
            "--transport",
            "anthropic_messages",
            "--base-url",
            "https://example.invalid",
        ],
    );
    let removed = run_json(&home, &["config", "providers", "remove", "script-test"]);
    assert_eq!(
        removed,
        json!({
            "applied_via": "offline_store",
            "provider": "script-test",
            "status": "removed"
        })
    );
}

#[test]
fn config_provider_set_reports_model_discovery_state_and_next_step() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");

    let set = run_json_with_env(
        &home,
        &[
            "config",
            "providers",
            "set",
            "script-gateway",
            "--transport",
            "openai_chat_completions",
            "--base-url",
            "https://gateway.example.invalid:8080",
            "--credential-source",
            "env",
            "--credential-kind",
            "api_key",
            "--credential-env",
            "SCRIPT_GATEWAY_API_KEY",
        ],
        &[("SCRIPT_GATEWAY_API_KEY", "test-key")],
    );
    assert_eq!(set["applied_via"], "offline_store");
    assert_eq!(set["provider"]["id"], "script-gateway");
    assert_eq!(set["provider"]["transport"], "openai_chat_completions");
    assert_eq!(
        set["provider"]["base_url"],
        "https://gateway.example.invalid:8080"
    );
    assert_eq!(set["provider"]["auth"]["source"], "env");
    assert_eq!(set["provider"]["auth"]["kind"], "api_key");
    assert_eq!(set["provider"]["auth"]["env"], "SCRIPT_GATEWAY_API_KEY");

    // A saved provider with no discovered models yet must surface the discovery
    // state and the exact refresh command so scripted onboarding is actionable.
    let discovery = &set["model_discovery"];
    assert_eq!(discovery["provider"], "script-gateway");
    assert_eq!(discovery["state"], "missing");
    assert_eq!(discovery["supports_auto_refresh"], true);
    assert_eq!(discovery["credential_configured"], true);
    assert_eq!(discovery["refresh_in_flight"], false);
    assert_eq!(discovery["model_count"], 0);
    assert_eq!(
        set["next_step"],
        "holon config models refresh --provider script-gateway"
    );

    // Re-registering is idempotent for the script contract and keeps the same keys.
    let repeated = run_json(
        &home,
        &[
            "config",
            "providers",
            "set",
            "script-gateway",
            "--transport",
            "openai_chat_completions",
            "--base-url",
            "https://gateway.example.invalid:8080/v1",
            "--credential-source",
            "env",
            "--credential-kind",
            "api_key",
            "--credential-env",
            "SCRIPT_GATEWAY_API_KEY",
        ],
    );
    assert_eq!(repeated["provider"]["id"], "script-gateway");
    assert_eq!(repeated["model_discovery"]["state"], "missing");
    assert_eq!(
        repeated["next_step"],
        "holon config models refresh --provider script-gateway"
    );
}

#[test]
fn config_credentials_json_contract_is_stable_and_redacted() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");

    let set = run_json(
        &home,
        &[
            "config",
            "credentials",
            "--offline",
            "set",
            "demo",
            "--kind",
            "api_key",
            "--material",
            "super-secret",
        ],
    );
    assert_eq!(
        set,
        json!({
            "applied_via": "offline_store",
            "credential": {
                "configured": true,
                "kind": "api_key",
                "profile": "demo",
                "has_material": true,
                "has_username": false,
                "has_password": false,
                "has_oauth": false,
                "field_keys": [],
                "header_keys": []
            }
        })
    );

    let list = run_json(&home, &["config", "credentials", "--offline", "list"]);
    assert_eq!(
        list,
        json!([
            {
                "configured": true,
                "kind": "api_key",
                "profile": "demo",
                "has_material": true,
                "has_username": false,
                "has_password": false,
                "has_oauth": false,
                "field_keys": [],
                "header_keys": []
            }
        ])
    );
    assert!(
        !list.to_string().contains("super-secret"),
        "credential list JSON must not expose credential material"
    );

    let removed = run_json(
        &home,
        &["config", "credentials", "--offline", "remove", "demo"],
    );
    assert_eq!(
        removed,
        json!({
            "applied_via": "offline_store",
            "credential": {
                "configured": false,
                "kind": "api_key",
                "profile": "demo",
                "has_material": false,
                "has_username": false,
                "has_password": false,
                "has_oauth": false,
                "field_keys": [],
                "header_keys": []
            }
        })
    );

    let empty_list = run_json(&home, &["config", "credentials", "--offline", "list"]);
    assert_eq!(empty_list, json!([]));
}

#[test]
fn config_set_auth_single_key_writes_fail_closed_without_persisting() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let config_path = home.path().join("config.json");

    // Issue #4725 order A: the first OIDC sub-key write on the default local
    // mode is rejected instead of persisting an invalid section. Order B
    // (mode first) is rejected by the same candidate validation.
    for (key, value) in [
        ("auth.oidc.issuer_url", "https://sso.example.com"),
        ("auth.mode", "oidc"),
    ] {
        let (stdout, stderr) = run_failure_with_env(&home, &["config", "set", key, value], &[]);
        assert!(
            stdout.is_empty(),
            "failed auth set should not emit JSON stdout: {stdout}"
        );
        assert!(
            stderr.contains("single-key auth writes cannot reach this state"),
            "stderr should explain the rejection for {key}: {stderr}"
        );
        assert!(
            stderr.contains("holon config set auth --file"),
            "stderr should point at the atomic migration for {key}: {stderr}"
        );
    }

    // Rejected writes never persist: the fresh home has no config.json and
    // the effective auth mode is still the unset local default.
    assert!(
        !config_path.exists(),
        "rejected auth writes must not create config.json"
    );
    let mode = run_json(&home, &["config", "get", "auth.mode"]);
    assert_eq!(mode, json!(null));
}

#[test]
fn config_set_auth_file_migrates_oidc_atomically_and_back() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let auth_path = home.path().join("auth-oidc.json");
    std::fs::write(
        &auth_path,
        r#"{
            "mode": "oidc",
            "oidc": {
                "issuer_url": "https://auth.example.com/realms/holon",
                "client_id": "holon-client",
                "client_secret_env": "HOLON_OIDC_CLIENT_SECRET",
                "redirect_uri": "http://localhost:7878/api/auth/oidc/callback"
            }
        }"#,
    )
    .expect("write auth section file");
    let auth_file = auth_path.to_string_lossy().into_owned();

    let (set, set_stderr) =
        run_json_with_stderr(&home, &["config", "set", "auth", "--file", &auth_file]);
    assert_eq!(set_stderr, "applied_via=offline_store\n");
    assert_eq!(set["mode"], json!("oidc"));
    assert_eq!(set["oidc"]["client_id"], json!("holon-client"));

    let mode = run_json(&home, &["config", "get", "auth.mode"]);
    assert_eq!(mode, json!("oidc"));
    let section = run_json(&home, &["config", "get", "auth"]);
    assert_eq!(
        section["oidc"]["issuer_url"],
        json!("https://auth.example.com/realms/holon")
    );

    // The persisted file holds the complete, valid section in one write.
    let persisted: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(persisted["auth"]["mode"], json!("oidc"));
    assert_eq!(
        persisted["auth"]["oidc"]["client_secret_env"],
        json!("HOLON_OIDC_CLIENT_SECRET")
    );

    // A minimal local section migrates back atomically.
    let local_path = home.path().join("auth-local.json");
    std::fs::write(&local_path, r#"{"mode":"local"}"#).expect("write local auth section");
    let local_file = local_path.to_string_lossy().into_owned();
    let (set, set_stderr) =
        run_json_with_stderr(&home, &["config", "set", "auth", "--file", &local_file]);
    assert_eq!(set_stderr, "applied_via=offline_store\n");
    assert_eq!(set["mode"], json!("local"));
    assert!(set.get("oidc").is_none());
    let mode = run_json(&home, &["config", "get", "auth.mode"]);
    assert_eq!(mode, json!("local"));
}

#[test]
fn config_commands_repair_invalid_persisted_auth() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    // The locked state from issue #4725: local mode with an oidc section,
    // hand-written to simulate the pre-fix partial write.
    std::fs::write(
        home.path().join("config.json"),
        r#"{"auth":{"mode":"local","oidc":{"issuer_url":"https://sso.example.com","client_id":"holon"}}}"#,
    )
    .expect("write broken config");

    // config get stays usable and reports the diagnostic on stderr.
    let (mode, stderr) = run_json_with_stderr(&home, &["config", "get", "auth.mode"]);
    assert_eq!(mode, json!("local"));
    assert!(
        stderr.contains("persisted auth config is invalid"),
        "stderr should carry the invalid-auth diagnostic: {stderr}"
    );
    assert!(
        stderr.contains("holon config set auth --file"),
        "stderr should point at the atomic repair: {stderr}"
    );

    // The atomic --file write repairs the broken config.
    let auth_path = home.path().join("auth-oidc.json");
    std::fs::write(
        &auth_path,
        r#"{"mode":"oidc","oidc":{"issuer_url":"https://auth.example.com/realms/holon","client_id":"holon"}}"#,
    )
    .expect("write auth section file");
    let auth_file = auth_path.to_string_lossy().into_owned();
    let (set, _) = run_json_with_stderr(&home, &["config", "set", "auth", "--file", &auth_file]);
    assert_eq!(set["mode"], json!("oidc"));

    // After the repair the diagnostic disappears and the mode reads back.
    let mode = run_json(&home, &["config", "get", "auth.mode"]);
    assert_eq!(mode, json!("oidc"));
}

#[test]
fn serve_stays_fail_closed_with_actionable_error_on_invalid_auth() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4","fallbacks":[]},"auth":{"mode":"local","oidc":{"issuer_url":"https://sso.example.com","client_id":"holon"}}}"#,
    )
    .expect("write broken config");

    let (stdout, stderr) = run_failure_with_env(&home, &["serve"], &[]);
    assert!(
        stdout.is_empty(),
        "failed serve should not emit stdout: {stdout}"
    );
    assert!(
        stderr.contains("persisted auth config is invalid"),
        "serve should fail closed with a diagnostic: {stderr}"
    );
    assert!(
        stderr.contains("holon config set auth --file"),
        "serve error should point at the atomic repair: {stderr}"
    );
}

#[test]
fn config_set_auth_file_flag_validates_usage() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let auth_path = home.path().join("auth.json");
    std::fs::write(&auth_path, r#"{"mode":"oidc"}"#).expect("write auth section file");
    let auth_file = auth_path.to_string_lossy().into_owned();

    // --file is reserved for the auth key.
    let (stdout, stderr) = run_failure_with_env(
        &home,
        &["config", "set", "model.default", "--file", &auth_file],
        &[],
    );
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("`--file` is only supported for the 'auth' key"),
        "stderr should reject non-auth --file usage: {stderr}"
    );

    // A missing file fails without writing.
    let missing = home
        .path()
        .join("missing.json")
        .to_string_lossy()
        .into_owned();
    let (stdout, stderr) =
        run_failure_with_env(&home, &["config", "set", "auth", "--file", &missing], &[]);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("failed to read auth section file"),
        "stderr should name the unreadable file: {stderr}"
    );

    // An invalid section file is rejected before any write.
    let invalid_path = home.path().join("invalid.json");
    std::fs::write(
        &invalid_path,
        r#"{"mode":"local","oidc":{"issuer_url":"https://s.example.com","client_id":"x"}}"#,
    )
    .expect("write invalid auth section");
    let invalid_file = invalid_path.to_string_lossy().into_owned();
    let (stdout, stderr) = run_failure_with_env(
        &home,
        &["config", "set", "auth", "--file", &invalid_file],
        &[],
    );
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("not a valid auth section"),
        "stderr should reject the invalid section: {stderr}"
    );
    assert!(!home.path().join("config.json").exists());
}

#[test]
fn config_set_prefers_running_daemon_runtime_config_api() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);

    let (set, set_stderr) = {
        let mut command = isolated_holon_command(&home);
        command.env("HOLON_HTTP_ADDR", &addr);
        let output = command
            .args(["config", "set", "model.default", "openai/gpt-4.1"])
            .output()
            .expect("run holon config set");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(
            output.status.code(),
            Some(0),
            "config set failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        (
            serde_json::from_str::<Value>(&stdout).expect("set stdout should be JSON"),
            stderr,
        )
    };
    assert_eq!(set, json!("openai@default/gpt-4.1"));
    assert!(
        set_stderr.contains("applied_via=daemon_api\n"),
        "stderr should report daemon application path: {set_stderr}"
    );

    let get = run_json_with_env(
        &home,
        &["config", "get", "model.default"],
        &[("HOLON_HTTP_ADDR", &addr)],
    );
    assert_eq!(get, json!("openai@default/gpt-4.1"));

    let (unset, unset_stderr) = {
        let mut command = isolated_holon_command(&home);
        command.env("HOLON_HTTP_ADDR", &addr);
        let output = command
            .args(["config", "unset", "model.default"])
            .output()
            .expect("run holon config unset");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(
            output.status.code(),
            Some(0),
            "config unset failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        (
            serde_json::from_str::<Value>(&stdout).expect("unset stdout should be JSON"),
            stderr,
        )
    };
    assert_eq!(
        unset,
        json!({
            "key": "model.default",
            "status": "unset"
        })
    );
    assert!(
        unset_stderr.contains("applied_via=daemon_api\n"),
        "stderr should report daemon application path: {unset_stderr}"
    );

    for (case, value) in [
        ("home_dir", "/tmp/other-home"),
        ("runtime.scheduler", "legacy"),
    ] {
        let (stdout, stderr) = run_failure_with_env(
            &home,
            &["config", "set", case, value],
            &[("HOLON_HTTP_ADDR", &addr)],
        );
        assert!(
            stdout.is_empty(),
            "case={case}: unexpected stdout: {stdout}"
        );
        assert!(
            stderr.contains(&format!("daemon rejected runtime config update for {case}")),
            "case={case}: {stderr}"
        );
        assert!(
            stderr.contains("unsupported or startup-only config key"),
            "case={case}: {stderr}"
        );
    }
}

#[test]
fn dedicated_provider_writes_reload_atomically_when_daemon_is_running() {
    let _guard = serve_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    let cache = json!({
        "providers": {"reload-probe": {
            "provider": "reload-probe",
            "fetched_at": chrono::Utc::now(),
            "models": [{
                "model_ref": "reload-probe/probe-model",
                "display_name": "Probe model",
                "description": "Fixture",
                "source": "remote_discovered"
            }]
        }}
    });
    std::fs::write(
        home.path().join("model-discovery-cache.json"),
        serde_json::to_vec(&cache).unwrap(),
    )
    .unwrap();
    let (serve, addr) = spawn_local_serve(&home);
    let runtime = read_runtime_config(&addr);
    let previous = runtime["reload"]["requested_generation"].as_u64().unwrap();
    let env = [("HOLON_HTTP_ADDR", addr.as_str())];
    // An explicit HTTP endpoint selects the daemon's config, not the CLI home.
    let cli_home = tempfile::tempdir().unwrap();
    let set = run_json_with_env(
        &cli_home,
        &[
            "config",
            "providers",
            "set",
            "reload-probe",
            "--transport",
            "openai_chat_completions",
            "--base-url",
            "http://127.0.0.1:9/v1",
        ],
        &env,
    );
    assert_eq!(set["provider"]["id"], "reload-probe");
    assert!(!cli_home.path().join("config.json").exists());
    let configured = wait_for_dedicated_config_reload(&addr, &set, previous);
    assert!(runtime_provider(&configured, "reload-probe").is_some());
    let models = read_config_test_api(&addr, "/api/models");
    assert!(models["available_models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|model| model["model_ref"] == "reload-probe/probe-model"));
    let generation = set["reload_generation"].as_u64().unwrap();

    let header = run_json_with_env(
        &home,
        &[
            "config",
            "providers",
            "headers",
            "set",
            "reload-probe",
            "--endpoint",
            "default",
            "--header",
            "X-Probe=redacted-value",
        ],
        &env,
    );
    assert_eq!(header["header_names"], json!(["x-probe"]));
    assert!(!header.to_string().contains("redacted-value"));
    wait_for_dedicated_config_reload(&addr, &header, generation);
    let unset = run_json_with_env(
        &home,
        &[
            "config",
            "providers",
            "headers",
            "unset",
            "reload-probe",
            "--endpoint",
            "default",
            "--name",
            "X-Probe",
        ],
        &env,
    );
    assert_eq!(unset["status"], "unset");
    wait_for_dedicated_config_reload(&addr, &unset, header["reload_generation"].as_u64().unwrap());

    let config_file = home.path().join("config.json");
    let before = std::fs::read(&config_file).unwrap();
    let rejected = isolated_holon_command(&home)
        .env("HOLON_HTTP_ADDR", &addr)
        .args([
            "config",
            "providers",
            "set",
            "partially-invalid",
            "--transport",
            "openai_chat_completions",
            "--base-url",
            "not-a-url",
        ])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("daemon rejected"));
    assert_eq!(std::fs::read(&config_file).unwrap(), before);
    assert_eq!(
        read_runtime_config(&addr)["reload"]["requested_generation"],
        unset["reload_generation"]
    );

    let removed = run_json_with_env(
        &home,
        &["config", "providers", "remove", "reload-probe"],
        &env,
    );
    assert_eq!(removed["status"], "removed");
    let runtime = wait_for_dedicated_config_reload(
        &addr,
        &removed,
        unset["reload_generation"].as_u64().unwrap(),
    );
    assert!(runtime_provider(&runtime, "reload-probe").is_none());
    let missing = run_json_with_env(
        &home,
        &["config", "providers", "remove", "reload-probe"],
        &env,
    );
    assert_eq!(missing["status"], "not_configured");
    assert_eq!(missing["applied_via"], "daemon_api");
    assert_eq!(missing["reload_generation"], removed["reload_generation"]);

    drop(serve);
    // Keep targeting the same endpoint after it has shut down.
    let offline = run_json_with_env(
        &home,
        &[
            "config",
            "providers",
            "set",
            "reload-probe",
            "--transport",
            "openai_chat_completions",
            "--base-url",
            "http://127.0.0.1:9/v1",
        ],
        &env,
    );
    assert_eq!(offline["applied_via"], "offline_store");
    assert!(offline.get("reload_generation").is_none());
}

#[test]
fn dedicated_credential_writes_reload_without_exposing_material() {
    let _guard = serve_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    let profile = "example/profile %";
    run_json(
        &home,
        &[
            "config",
            "providers",
            "set",
            "credential-probe",
            "--transport",
            "openai_chat_completions",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--credential-source",
            "auth_profile",
            "--credential-kind",
            "api_key",
            "--credential-profile",
            profile,
        ],
    );
    let (_serve, addr) = spawn_local_serve(&home);
    let runtime = read_runtime_config(&addr);
    assert_eq!(
        runtime_provider(&runtime, "credential-probe").unwrap()["credential_configured"],
        false
    );
    let env = [("HOLON_HTTP_ADDR", addr.as_str())];
    let secret = "synthetic-credential-fixture";
    let set = run_json_with_env(
        &home,
        &[
            "config",
            "credentials",
            "set",
            profile,
            "--kind",
            "api_key",
            "--material",
            secret,
            "--field",
            "extra=synthetic-field-fixture",
        ],
        &env,
    );
    assert_eq!(
        set["credential"],
        json!({
            "profile": profile,
            "kind": "api_key",
            "configured": true,
            "has_material": true,
            "has_username": false,
            "has_password": false,
            "has_oauth": false,
            "field_keys": ["extra"],
            "header_keys": []
        })
    );
    assert!(!set.to_string().contains(secret));
    assert!(!set.to_string().contains("synthetic-field-fixture"));
    let updated = wait_for_dedicated_config_reload(
        &addr,
        &set,
        runtime["reload"]["requested_generation"].as_u64().unwrap(),
    );
    assert_eq!(
        runtime_provider(&updated, "credential-probe").unwrap()["credential_configured"],
        true
    );
    assert!(!updated.to_string().contains(secret));

    let removed = run_json_with_env(&home, &["config", "credentials", "remove", profile], &env);
    assert_eq!(removed["credential"]["configured"], false);
    let updated = wait_for_dedicated_config_reload(
        &addr,
        &removed,
        set["reload_generation"].as_u64().unwrap(),
    );
    assert_eq!(
        runtime_provider(&updated, "credential-probe").unwrap()["credential_configured"],
        false
    );
}

fn read_config_test_api(addr: &str, path: &str) -> Value {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .get(format!("http://{addr}{path}"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .unwrap()
}

fn read_runtime_config(addr: &str) -> Value {
    read_config_test_api(addr, "/api/control/runtime/config")
}

fn runtime_provider<'a>(runtime: &'a Value, id: &str) -> Option<&'a Value> {
    runtime["runtime_surface"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["id"] == id)
}

fn wait_for_dedicated_config_reload(addr: &str, result: &Value, previous: u64) -> Value {
    assert_eq!(result["applied_via"], "daemon_api");
    let generation = result["reload_generation"].as_u64().unwrap();
    assert_eq!(
        generation,
        previous + 1,
        "one mutation schedules one reload"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let runtime = read_runtime_config(addr);
        assert_ne!(
            runtime["reload"]["state"], "failed",
            "{}",
            runtime["reload"]
        );
        if runtime["reload"]["completed_generation"].as_u64().unwrap() >= generation {
            return runtime;
        }
        assert!(
            Instant::now() < deadline,
            "reload {generation} did not complete"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn onboard_json_contract_is_secret_safe_and_actionable() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");

    let default_report = run_json(&home, &["onboard"]);
    assert_eq!(default_report["schema_version"], json!(1));
    assert!(
        default_report["sections"].is_array(),
        "non-TTY onboard output should remain scriptable JSON: {default_report}"
    );
    let _set = run_json(
        &home,
        &[
            "config",
            "credentials",
            "--offline",
            "set",
            "demo",
            "--kind",
            "api_key",
            "--material",
            "super-secret",
        ],
    );

    let value = run_json(&home, &["onboard", "--json"]);
    assert_eq!(value["schema_version"], json!(1));
    assert!(
        value["sections"].as_array().is_some_and(|sections| {
            sections
                .iter()
                .any(|section| section["id"] == "model_provider")
        }),
        "onboard report should include model provider diagnostics: {value}"
    );
    let model_provider = value["sections"]
        .as_array()
        .and_then(|sections| {
            sections
                .iter()
                .find(|section| section["id"] == "model_provider")
        })
        .expect("onboard report should include a model provider section");
    assert_eq!(
        model_provider["actions"][0]["command"],
        json!(["holon", "onboard"]),
        "missing provider diagnostics should point back to the complete onboarding flow: {value}"
    );
    match value.get("next_actions") {
        Some(next_actions) => assert!(
            next_actions.as_array().is_some(),
            "onboard report next_actions should be an array when present: {value}"
        ),
        None => assert_eq!(
            value["status"],
            json!("configured"),
            "onboard report should omit next_actions only when fully configured: {value}"
        ),
    }
    assert!(
        !value.to_string().contains("super-secret"),
        "onboard JSON must not expose credential material"
    );
}

#[test]
fn timer_edit_preserves_schedule_and_supports_clear_and_legacy_alias() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);
    let envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "main"),
    ];
    let run = |args: &[&str]| run_json_with_env(&home, args, &envs);
    run(&["agent", "create", "main"]);
    let original = run(&[
        "timer",
        "create",
        "--after-ms",
        "120000",
        "--title",
        "Display",
        "--instruction",
        "Before",
    ]);
    let id = original["id"].as_str().expect("timer ID");
    assert_eq!(original["summary"], "Before");
    let edited = run(&["timer", "edit", id, "--clear-title", "--summary", "After"]);
    let mut expected = original.clone();
    expected["title"] = Value::Null;
    expected["instruction"] = Value::String("After".into());
    expected["summary"] = Value::String("After".into());
    assert_eq!(edited, expected);
    let (stdout, stderr) =
        run_failure_with_env(&home, &["timer", "edit", id, "--title", " \t "], &envs);
    assert!(stdout.is_empty());
    assert!(stderr.contains("timer title must not be blank"), "{stderr}");
    let cleared = run(&["timer", "edit", id, "--clear-instruction"]);
    expected["instruction"] = Value::Null;
    expected["summary"] = Value::Null;
    assert_eq!(cleared, expected);
    let timers = run(&["timer", "list"]);
    assert_eq!(
        timers
            .as_array()
            .unwrap()
            .iter()
            .find(|timer| timer["id"] == id),
        Some(&expected)
    );
}

#[test]
fn timer_pause_and_resume_preserve_json_and_schedule() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);
    let envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "timer-cli-default"),
    ];
    let run = |args: &[&str]| run_json_with_env(&home, args, &envs);
    run(&["agent", "create", "main"]);
    run(&["agent", "create", "timer-cli-default"]);
    run(&["agent", "create", "timer-cli-other"]);

    let assert_terminal_conflict = |id: &str, agent_args: &[&str]| {
        for operation in ["pause", "resume"] {
            let mut args = vec!["timer", operation, id];
            args.extend_from_slice(agent_args);
            let (stdout, stderr) = run_failure_with_env(&home, &args, &envs);
            assert!(stdout.is_empty(), "failed {operation} should not emit JSON");
            assert!(
                stderr.contains(&format!("cannot {operation} terminal timer {id}")),
                "expected the control-plane conflict diagnostic, got: {stderr}"
            );
        }
    };

    for (agent_id, agent_args) in [
        ("timer-cli-default", &[][..]),
        ("timer-cli-other", &["--agent", "timer-cli-other"][..]),
    ] {
        let mut create_args = vec!["timer", "create", "--after-ms", "120000"];
        create_args.extend_from_slice(agent_args);
        let created = run(&create_args);
        let id = created["id"].as_str().expect("timer ID");
        let change = |operation| {
            let mut args = vec!["timer", operation, id];
            args.extend_from_slice(agent_args);
            run(&args)
        };

        let paused = change("pause");
        assert_eq!(paused["id"], id);
        assert_eq!(paused["agent_id"], agent_id);
        assert_eq!(paused["status"], "paused");
        assert_eq!(paused.get("next_fire_at"), Some(&Value::Null));
        let frozen = paused["paused_remaining_ms"]
            .as_u64()
            .expect("paused timer has a frozen delay");
        assert!(frozen > 0 && frozen <= 120_000);
        let paused_again = change("pause");
        assert_eq!(paused_again["status"], "paused");
        assert_eq!(paused_again["paused_remaining_ms"], frozen);
        assert_eq!(paused_again.get("next_fire_at"), Some(&Value::Null));

        let resumed = change("resume");
        assert_eq!(resumed["id"], id);
        assert_eq!(resumed["agent_id"], agent_id);
        assert_eq!(resumed["status"], "active");
        assert!(resumed["next_fire_at"].is_string());
        assert!(resumed.get("paused_remaining_ms").is_none());
        let resumed_again = change("resume");
        assert_eq!(resumed_again["status"], "active");
        assert_eq!(resumed_again["next_fire_at"], resumed["next_fire_at"]);

        assert_eq!(change("cancel")["status"], "cancelled");
        assert_terminal_conflict(id, agent_args);
    }

    let one_shot = run(&["timer", "create", "--after-ms", "150"]);
    let id = one_shot["id"].as_str().expect("one-shot timer ID");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let timers = run(&["timer", "list"]);
        let timer = timers
            .as_array()
            .expect("timer list")
            .iter()
            .find(|timer| timer["id"] == id)
            .expect("one-shot timer is listed");
        if timer["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "one-shot timer did not complete: {timer}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    assert_terminal_conflict(id, &[]);
}

fn parse_cli_deletion_diagnostics(stderr: &str) -> BTreeMap<&'static str, String> {
    let mut fields = BTreeMap::new();
    for line in stderr.lines() {
        let Some(rest) = line.trim().strip_prefix("deletion_diagnostics:") else {
            continue;
        };
        for pair in rest.split_whitespace() {
            let Some((key, raw_val)) = pair.split_once('=') else {
                continue;
            };
            let canonical_key = match key {
                "request_id" => Some("request_id"),
                "http_status" => Some("http_status"),
                "domain" => Some("domain"),
                "code" => Some("code"),
                "retryable" => Some("retryable"),
                "actor" => Some("actor"),
                "operation" => Some("operation"),
                "deletion_stage" => Some("deletion_stage"),
                "phase" => Some("phase"),
                "deletion_accepted" => Some("deletion_accepted"),
                "persistence_certainty" => Some("persistence_certainty"),
                "sqlite_code_status" => Some("sqlite_code_status"),
                "sqlite_code" => Some("sqlite_code"),
                "sqlite_extended_code" => Some("sqlite_extended_code"),
                "error_category" => Some("error_category"),
                "missing_evidence" => Some("missing_evidence"),
                "deletion_id" => Some("deletion_id"),
                "deletion_job_created" => Some("deletion_job_created"),
                _ => None,
            };
            if let (Some(canonical), Some(clean_val)) =
                (canonical_key, sanitize_test_evidence_token(raw_val))
            {
                fields.insert(canonical, clean_val);
            }
        }
    }
    if fields.is_empty() {
        // Fallback bounded classification for non-5xx HTTP errors without
        // dumping raw stderr text, paths, SQL, or credentials.
        for line in stderr.lines() {
            if let Some((_, after_http)) = line.split_once("returned HTTP ") {
                let status_tok = after_http
                    .split(|ch: char| !ch.is_ascii_digit())
                    .next()
                    .unwrap_or_default();
                if let Some(clean_status) = sanitize_test_evidence_token(status_tok) {
                    fields.insert("http_status", clean_status);
                }
            }
            if let (Some(open), Some(close)) = (line.rfind('['), line.rfind(']')) {
                if open + 1 < close {
                    if let Some(clean_code) = sanitize_test_evidence_token(&line[open + 1..close]) {
                        fields.insert("code", clean_code);
                    }
                }
            }
        }
    }
    fields
}

fn format_attributed_delete_failure(
    attempt_label: &str,
    exit_code: Option<i32>,
    stderr: &str,
    live_stderr: Option<&LiveStderrCapture>,
) -> String {
    let client_fields = parse_cli_deletion_diagnostics(stderr);
    let server_fields = client_fields
        .get("request_id")
        .filter(|id| id.as_str() != "missing")
        .and_then(|request_id| {
            live_stderr.and_then(|capture| {
                capture.find_correlated_http_5xx(request_id, Duration::from_millis(250))
            })
        });
    let format_map = |map: &BTreeMap<&'static str, String>| -> String {
        if map.is_empty() {
            "none".to_owned()
        } else {
            map.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        }
    };
    let server_summary = match server_fields.as_ref() {
        Some(map) => format_map(map),
        None => "unmatched_or_not_5xx".to_owned(),
    };
    format!(
        "holon agent delete failed at attempt={attempt_label} exit_code={exit_code:?}\n\
         client_evidence: {}\n\
         server_5xx_evidence: {server_summary}",
        format_map(&client_fields),
    )
}

#[derive(Default)]
struct OfflineResponsesModelState {
    shutdown: bool,
    started_requests: usize,
    completed_requests: usize,
    in_flight_requests: usize,
    hold_next: bool,
    holding: bool,
    held_requests: usize,
}

#[derive(Clone, Copy)]
struct OfflineResponsesModelSnapshot {
    started: usize,
    completed: usize,
    in_flight: usize,
    held: usize,
}

/// Loopback-only controllable OpenAI `/v1/responses` stub for offline CLI
/// creation tests. Never contacts external networks and optionally holds one
/// default bootstrap intro turn in flight for deterministic pre-settlement
/// vs post-settlement synchronization.
struct OfflineLocalResponsesModel {
    addr: std::net::SocketAddr,
    shared: Arc<(Mutex<OfflineResponsesModelState>, Condvar)>,
    accept_thread: Option<thread::JoinHandle<()>>,
}

impl OfflineLocalResponsesModel {
    fn start() -> Self {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind offline local responses stub");
        let addr = listener.local_addr().expect("offline stub local_addr");
        let shared = Arc::new((
            Mutex::new(OfflineResponsesModelState::default()),
            Condvar::new(),
        ));
        let accept_shared = Arc::clone(&shared);
        let accept_thread = thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else {
                    break;
                };
                {
                    let (lock, _) = &*accept_shared;
                    if lock
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .shutdown
                    {
                        break;
                    }
                }
                let conn_shared = Arc::clone(&accept_shared);
                thread::spawn(move || {
                    handle_offline_local_responses_connection(&mut stream, &conn_shared);
                });
            }
        });
        Self {
            addr,
            shared,
            accept_thread: Some(accept_thread),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn snapshot(&self) -> OfflineResponsesModelSnapshot {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        OfflineResponsesModelSnapshot {
            started: state.started_requests,
            completed: state.completed_requests,
            in_flight: state.in_flight_requests,
            held: state.held_requests,
        }
    }

    fn completed_requests(&self) -> usize {
        self.snapshot().completed
    }

    fn hold_next_response(&self) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.hold_next = true;
        cvar.notify_all();
    }

    fn wait_until_holding(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while !state.holding {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for offline local model to hold default intro turn: \
                 started={} completed={} in_flight={} held={}",
                state.started_requests,
                state.completed_requests,
                state.in_flight_requests,
                state.held_requests
            );
            let (next_state, _) = cvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next_state;
        }
    }

    fn release_handle(&self) -> Arc<(Mutex<OfflineResponsesModelState>, Condvar)> {
        Arc::clone(&self.shared)
    }
}

fn release_held_offline_responses(shared: &Arc<(Mutex<OfflineResponsesModelState>, Condvar)>) {
    let (lock, cvar) = &**shared;
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    state.hold_next = false;
    state.holding = false;
    cvar.notify_all();
}

impl Drop for OfflineLocalResponsesModel {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.shutdown = true;
            state.hold_next = false;
            state.holding = false;
            cvar.notify_all();
        }
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn read_offline_http_post_request(stream: &mut std::net::TcpStream) -> Option<(String, Value)> {
    use std::io::Read;

    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .ok()?;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 256 * 1024 {
            return None;
        }
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut req_line = lines.next()?.split_whitespace();
    if req_line.next()? != "POST" {
        return None;
    }
    let path = req_line.next()?.to_owned();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_length > 4 * 1024 * 1024 {
        return None;
    }
    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..read]);
    }
    let body = serde_json::from_slice(&buf[body_start..body_start + content_length])
        .unwrap_or_else(|_| json!({}));
    Some((path, body))
}

fn write_offline_http_response(
    stream: &mut std::net::TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &str,
) {
    use std::io::Write;

    let reply = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn handle_offline_local_responses_connection(
    stream: &mut std::net::TcpStream,
    shared: &Arc<(Mutex<OfflineResponsesModelState>, Condvar)>,
) {
    let Some((path, req_body)) = read_offline_http_post_request(stream) else {
        return;
    };
    if !path.ends_with("/responses") {
        write_offline_http_response(
            stream,
            501,
            "Not Implemented",
            "application/json",
            r#"{"error":{"message":"endpoint not implemented in offline stub","type":"server_error"}}"#,
        );
        return;
    }

    let seq = {
        let (lock, cvar) = &**shared;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.started_requests += 1;
        state.in_flight_requests += 1;
        let seq = state.started_requests;
        if state.hold_next {
            state.hold_next = false;
            state.holding = true;
            state.held_requests += 1;
            cvar.notify_all();
            while state.holding && !state.shutdown {
                state = cvar
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        } else {
            cvar.notify_all();
        }
        seq
    };

    let response_obj = json!({
        "id": format!("resp_offline_{seq}"),
        "object": "response",
        "status": "completed",
        "usage": { "input_tokens": 4, "output_tokens": 1 },
        "output": [
            {
                "type": "message",
                "role": "assistant",
                "status": "completed",
                "content": [{ "type": "output_text", "text": "offline-intro-settled" }]
            }
        ]
    });
    if req_body.get("stream") == Some(&json!(true)) {
        let completed_event = json!({
            "type": "response.completed",
            "response": response_obj,
        });
        let sse = format!("event: response.completed\ndata: {completed_event}\n\n");
        write_offline_http_response(stream, 200, "OK", "text/event-stream", &sse);
    } else {
        write_offline_http_response(
            stream,
            200,
            "OK",
            "application/json",
            &response_obj.to_string(),
        );
    }

    let (lock, cvar) = &**shared;
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    state.in_flight_requests = state.in_flight_requests.saturating_sub(1);
    state.completed_requests += 1;
    cvar.notify_all();
}

fn spawn_offline_local_serve(
    home: &tempfile::TempDir,
    model_base_url: &str,
) -> (ServeChild, String) {
    let mut command = isolated_offline_holon_command(home, model_base_url);
    command.args(["serve", "--listen", "127.0.0.1:0"]);
    spawn_serve_command(command)
}

fn run_offline_json_with_env(
    home: &tempfile::TempDir,
    model_base_url: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Value {
    let mut command = isolated_offline_holon_command(home, model_base_url);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.args(args).output().expect("run offline holon CLI");
    assert_success(output, args)
}

fn run_attributed_delete_command_json(
    mut command: Command,
    serve: &ServeChild,
    attempt_label: &str,
    agent_id: &str,
) -> Value {
    let args = ["agent", "delete", agent_id, "-y", "--json"];
    let output = command
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("run holon delete ({attempt_label}): {error}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.code() != Some(0) {
        panic!(
            "{}",
            format_attributed_delete_failure(
                attempt_label,
                output.status.code(),
                &stderr,
                Some(serve.stderr.as_ref()),
            )
        );
    }
    assert!(
        stderr.is_empty(),
        "stderr should stay empty on successful delete ({attempt_label})"
    );
    serde_json::from_str(&stdout).unwrap_or_else(|error| {
        panic!("stdout should be JSON on successful delete ({attempt_label}): {error}")
    })
}

fn run_offline_attributed_delete_json(
    home: &tempfile::TempDir,
    model_base_url: &str,
    serve: &ServeChild,
    attempt_label: &str,
    agent_id: &str,
    envs: &[(&str, &str)],
) -> Value {
    let mut command = isolated_offline_holon_command(home, model_base_url);
    for (key, value) in envs {
        command.env(key, value);
    }
    run_attributed_delete_command_json(command, serve, attempt_label, agent_id)
}

fn sanitize_scalar_or_missing(value: Option<&str>) -> String {
    value
        .and_then(sanitize_test_evidence_token)
        .unwrap_or_else(|| "missing".to_owned())
}

/// Read-only probe verifying for `(agent_id, expected_incarnation)` that:
/// 1. Identity is `active` at `expected_incarnation` with no active deletion job;
/// 2. All five background bootstrap steps (`template`, `runtime`, `workspace`,
///    `model`, `initial_message`) have reached `succeeded` (`status == "ready"`),
///    so no delayed default intro message can be enqueued afterward;
/// 3. The default intro turn for this incarnation has already run and durably
///    committed terminal completion (`turn_index >= 1`,
///    `last_turn_terminal.kind == "completed"`,
///    `last_turn_terminal.turn_index == turn_index`, no runtime failure);
/// 4. No turn, run, work item, or queued message remains pending or in flight.
///
/// Returns `(is_settled, redacted_scalar_evidence)`.
fn probe_created_agent_intro_readiness(
    client: &reqwest::blocking::Client,
    addr: &str,
    agent_id: &str,
    expected_incarnation: u64,
    local_model: &OfflineLocalResponsesModel,
) -> (bool, String) {
    let fetch_json = |path: &str| -> (u16, Option<Value>) {
        let url = format!("http://{addr}{path}");
        match client.get(&url).send() {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let parsed = resp
                    .text()
                    .ok()
                    .and_then(|body| serde_json::from_str::<Value>(&body).ok());
                (code, parsed)
            }
            Err(_) => (0, None),
        }
    };

    let (detail_http, detail) = fetch_json(&format!("/api/control/agents/{agent_id}/detail"));
    let (status_http, status) = fetch_json(&format!("/api/agents/{agent_id}/status"));
    let (state_http, state_snap) = fetch_json(&format!("/api/agents/{agent_id}/state"));
    let (queue_http, queue) = fetch_json(&format!("/api/agents/{agent_id}/queue/messages"));
    let model_snap = local_model.snapshot();

    let detail_id_ok = detail
        .as_ref()
        .is_some_and(|d| d["identity"]["agent_id"].as_str() == Some(agent_id));
    let detail_incarnation = detail
        .as_ref()
        .and_then(|d| d["identity"]["incarnation"].as_u64());
    let detail_status = detail
        .as_ref()
        .and_then(|d| d["identity"]["status"].as_str());
    let deletion_status = detail
        .as_ref()
        .and_then(|d| d["deletion"]["status"].as_str());
    let no_active_deletion = detail.as_ref().is_some_and(|d| {
        d.get("deletion").is_none_or(Value::is_null)
            || (expected_incarnation > 1 && deletion_status == Some("completed"))
    });
    let bootstrap_status = detail
        .as_ref()
        .and_then(|d| d["bootstrap"]["status"].as_str());
    let step_status = |step: &str| -> Option<&str> {
        detail
            .as_ref()
            .and_then(|d| d["bootstrap"][step]["status"].as_str())
    };
    let t_step = step_status("template");
    let r_step = step_status("runtime");
    let w_step = step_status("workspace");
    let m_step = step_status("model");
    let i_step = step_status("initial_message");
    let all_steps_succeeded = [t_step, r_step, w_step, m_step, i_step]
        .into_iter()
        .all(|step| step == Some("succeeded"));

    let status_id_ok = status
        .as_ref()
        .is_some_and(|s| s["identity"]["agent_id"].as_str() == Some(agent_id));
    let status_incarnation = status
        .as_ref()
        .and_then(|s| s["identity"]["incarnation"].as_u64());
    let status_identity_state = status
        .as_ref()
        .and_then(|s| s["identity"]["status"].as_str());
    let runtime_status = status.as_ref().and_then(|s| s["agent"]["status"].as_str());
    let turn_index = status
        .as_ref()
        .and_then(|s| s["agent"]["turn_index"].as_u64());
    let state_incarnation = state_snap
        .as_ref()
        .and_then(|s| s["agent"]["identity"]["incarnation"].as_u64());
    let state_turn_index = state_snap
        .as_ref()
        .and_then(|s| s["agent"]["agent"]["turn_index"].as_u64());
    let terminal_kind = state_snap
        .as_ref()
        .and_then(|s| s["agent"]["agent"]["last_turn_terminal"]["kind"].as_str());
    let terminal_turn_index = state_snap
        .as_ref()
        .and_then(|s| s["agent"]["agent"]["last_turn_terminal"]["turn_index"].as_u64());
    let terminal_turn_id_present = state_snap.as_ref().is_some_and(|s| {
        s["agent"]["agent"]["last_turn_terminal"]["turn_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    });
    let state_current_turn_present = state_snap
        .as_ref()
        .is_none_or(|s| !s["agent"]["agent"]["current_turn_id"].is_null());
    let current_turn_present = status
        .as_ref()
        .is_none_or(|s| !s["agent"]["current_turn_id"].is_null());
    let current_run_present = status
        .as_ref()
        .is_none_or(|s| !s["agent"]["current_run_id"].is_null());
    let current_turn_wi_present = status
        .as_ref()
        .is_none_or(|s| !s["agent"]["current_turn_work_item_id"].is_null());
    let pending = status.as_ref().and_then(|s| s["agent"]["pending"].as_u64());
    let runtime_failure_present = state_snap
        .as_ref()
        .is_some_and(|s| !s["agent"]["agent"]["last_runtime_failure"].is_null());

    let queue_id_ok = queue
        .as_ref()
        .is_some_and(|q| q["agent_id"].as_str() == Some(agent_id));
    let queue_total = queue.as_ref().and_then(|q| q["total"].as_u64());
    let queue_entries_empty = queue
        .as_ref()
        .and_then(|q| q["entries"].as_array())
        .is_some_and(Vec::is_empty);

    let settled = detail_http == 200
        && status_http == 200
        && state_http == 200
        && queue_http == 200
        && detail_id_ok
        && detail_incarnation == Some(expected_incarnation)
        && detail_status == Some("active")
        && no_active_deletion
        && bootstrap_status == Some("ready")
        && all_steps_succeeded
        && status_id_ok
        && status_incarnation == Some(expected_incarnation)
        && status_identity_state == Some("active")
        && state_incarnation == Some(expected_incarnation)
        && runtime_status.is_some_and(|st| st != "awake_running")
        && turn_index.is_some_and(|idx| idx >= 1)
        && state_turn_index == turn_index
        && terminal_kind == Some("completed")
        && terminal_turn_index == turn_index
        && terminal_turn_id_present
        && !state_current_turn_present
        && !current_turn_present
        && !current_run_present
        && !current_turn_wi_present
        && pending == Some(0)
        && !runtime_failure_present
        && queue_id_ok
        && queue_total == Some(0)
        && queue_entries_empty
        && model_snap.in_flight == 0;

    let evidence = format!(
        "agent_id={} expected_incarnation={expected_incarnation} \
         detail_http={detail_http} detail_incarnation={detail_incarnation:?} detail_status={} \
         no_active_deletion={no_active_deletion} deletion_status={} bootstrap_status={} \
         bootstrap_steps=t:{}/r:{}/w:{}/m:{}/i:{} \
         status_http={status_http} status_incarnation={status_incarnation:?} \
         status_identity={} runtime_status={} turn_index={turn_index:?} \
         state_http={state_http} state_incarnation={state_incarnation:?} state_turn_index={state_turn_index:?} \
         terminal_kind={} terminal_turn_index={terminal_turn_index:?} \
         terminal_turn_id_present={terminal_turn_id_present} \
         state_current_turn_present={state_current_turn_present} \
         current_turn_present={current_turn_present} current_run_present={current_run_present} \
         current_turn_work_item_present={current_turn_wi_present} pending={pending:?} \
         runtime_failure_present={runtime_failure_present} \
         queue_http={queue_http} queue_total={queue_total:?} queue_entries_empty={queue_entries_empty} \
         local_model_started={} local_model_completed={} local_model_in_flight={} local_model_held={}",
        sanitize_scalar_or_missing(Some(agent_id)),
        sanitize_scalar_or_missing(detail_status),
        sanitize_scalar_or_missing(deletion_status),
        sanitize_scalar_or_missing(bootstrap_status),
        sanitize_scalar_or_missing(t_step),
        sanitize_scalar_or_missing(r_step),
        sanitize_scalar_or_missing(w_step),
        sanitize_scalar_or_missing(m_step),
        sanitize_scalar_or_missing(i_step),
        sanitize_scalar_or_missing(status_identity_state),
        sanitize_scalar_or_missing(runtime_status),
        sanitize_scalar_or_missing(terminal_kind),
        model_snap.started,
        model_snap.completed,
        model_snap.in_flight,
        model_snap.held,
    );
    (settled, evidence)
}

fn wait_for_created_agent_intro_settled_with_observer(
    serve: &mut ServeChild,
    addr: &str,
    agent_id: &str,
    expected_incarnation: u64,
    local_model: &OfflineLocalResponsesModel,
    mut on_unsettled_poll: impl FnMut(&str),
) {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build loopback readiness probe HTTP client");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last_evidence = String::from("no_probe_executed");
    loop {
        if let Ok(Some(exit_status)) = serve.child.try_wait() {
            panic!(
                "holon serve exited while waiting for created agent readiness \
                 (exit_code={:?})\nredacted_readiness_evidence: {last_evidence}",
                exit_status.code()
            );
        }
        let (settled, evidence) = probe_created_agent_intro_readiness(
            &client,
            addr,
            agent_id,
            expected_incarnation,
            local_model,
        );
        if settled {
            return;
        }
        last_evidence = evidence;
        on_unsettled_poll(&last_evidence);
        assert!(
            Instant::now() < deadline,
            "timed out waiting for created agent to finish bootstrap and settle intro turn\n\
             redacted_readiness_evidence: {last_evidence}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_created_agent_intro_settled(
    serve: &mut ServeChild,
    addr: &str,
    agent_id: &str,
    expected_incarnation: u64,
    local_model: &OfflineLocalResponsesModel,
) {
    wait_for_created_agent_intro_settled_with_observer(
        serve,
        addr,
        agent_id,
        expected_incarnation,
        local_model,
        |_| {},
    );
}

#[test]
fn agent_delete_then_recreate_reports_incarnation_json() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let local_model = OfflineLocalResponsesModel::start();
    let model_base_url = local_model.base_url();
    let (mut serve, addr) = spawn_offline_local_serve(&home, &model_base_url);
    let envs = [("HOLON_HTTP_ADDR", addr.as_str())];

    // Preserve the legacy-install fixture: the configured `main` agent
    // already exists, so the created agent is not selected as the default.
    run_offline_json_with_env(&home, &model_base_url, &["agent", "create", "main"], &envs);
    wait_for_created_agent_intro_settled(&mut serve, &addr, "main", 1, &local_model);

    let created = run_offline_json_with_env(
        &home,
        &model_base_url,
        &["agent", "create", "reborn-cli"],
        &envs,
    );
    assert_eq!(created["identity"]["incarnation"], json!(1));
    wait_for_created_agent_intro_settled(&mut serve, &addr, "reborn-cli", 1, &local_model);

    let deleted = run_offline_attributed_delete_json(
        &home,
        &model_base_url,
        &serve,
        "submit",
        "reborn-cli",
        &envs,
    );
    assert_eq!(deleted["job"]["status"], json!("pending"));
    // `--json` prints the initial job; poll the idempotent delete surface
    // until the background coordinator completes the job.
    let mut completed = false;
    for poll_index in 1..=20 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let attempt_label = format!("poll[{poll_index}]");
        let polled = run_offline_attributed_delete_json(
            &home,
            &model_base_url,
            &serve,
            &attempt_label,
            "reborn-cli",
            &envs,
        );
        if polled["job"]["status"] == json!("completed") {
            assert_eq!(polled["identity"]["status"], json!("deleted"));
            completed = true;
            break;
        }
    }
    assert!(completed, "deletion job should complete: {deleted}");

    // The released id recreates as a new incarnation.
    let recreated = run_offline_json_with_env(
        &home,
        &model_base_url,
        &["agent", "create", "reborn-cli"],
        &envs,
    );
    assert_eq!(recreated["identity"]["status"], json!("active"));
    assert_eq!(recreated["identity"]["incarnation"], json!(2));
    assert_eq!(recreated["receipt"]["created"], json!(true));
    wait_for_created_agent_intro_settled(&mut serve, &addr, "reborn-cli", 2, &local_model);
    assert_eq!(local_model.completed_requests(), 3);
}

#[test]
fn agent_delete_fixture_readiness_gate_prevents_pre_settlement_intro_turn_race() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let local_model = OfflineLocalResponsesModel::start();
    let model_base_url = local_model.base_url();
    let (mut serve, addr) = spawn_offline_local_serve(&home, &model_base_url);
    let envs = [("HOLON_HTTP_ADDR", addr.as_str())];

    run_offline_json_with_env(&home, &model_base_url, &["agent", "create", "main"], &envs);
    wait_for_created_agent_intro_settled(&mut serve, &addr, "main", 1, &local_model);
    assert_eq!(local_model.completed_requests(), 1);

    // Hold `reborn-cli` (incarnation 1)'s background default intro turn inside
    // the isolated local model so we can deterministically compare:
    // 1. Pre-fix fixture path: deleting right after `create` (even once bootstrap
    //    itself reports `ready`) collides with the unsettled intro turn and fails
    //    with HTTP 500 `runtime_db_error` (`deletion_execution_unsettled`).
    // 2. Fixed fixture path: `wait_for_created_agent_intro_settled` holds back
    //    submission while the intro turn is unsettled, unblocks once the local
    //    model turn commits terminal evidence, and the first ordinary `DELETE`
    //    immediately succeeds (`pending` -> `completed`/`deleted` -> incarnation 2).
    local_model.hold_next_response();
    let created = run_offline_json_with_env(
        &home,
        &model_base_url,
        &["agent", "create", "reborn-cli"],
        &envs,
    );
    assert_eq!(created["identity"]["incarnation"], json!(1));
    local_model.wait_until_holding(Duration::from_secs(15));

    let probe_client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build loopback probe client");
    let bootstrap_deadline = Instant::now() + Duration::from_secs(10);
    let unsettled_evidence = loop {
        let (settled, evidence) = probe_created_agent_intro_readiness(
            &probe_client,
            &addr,
            "reborn-cli",
            1,
            &local_model,
        );
        assert!(
            !settled,
            "readiness gate must not report settled while default intro turn is held: {evidence}"
        );
        if evidence.contains("bootstrap_status=ready") {
            break evidence;
        }
        assert!(
            Instant::now() < bootstrap_deadline,
            "bootstrap should reach ready while intro turn is held: {evidence}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert!(
        unsettled_evidence.contains("local_model_in_flight=1"),
        "{unsettled_evidence}"
    );

    // 1. Deterministic pre-fix control: immediate CLI delete without waiting for
    //    intro turn settlement fails with the exact `#6174` / `#6187` signature.
    let pre_fix_delete = isolated_offline_holon_command(&home, &model_base_url)
        .env("HOLON_HTTP_ADDR", &addr)
        .args(["agent", "delete", "reborn-cli", "-y", "--json"])
        .output()
        .expect("run pre-fix unguarded CLI delete");
    assert_eq!(pre_fix_delete.status.code(), Some(1));
    assert!(pre_fix_delete.stdout.is_empty());
    let pre_fix_stderr = String::from_utf8_lossy(&pre_fix_delete.stderr);
    let pre_fix_report = format_attributed_delete_failure(
        "pre_fix_unguarded_submit",
        pre_fix_delete.status.code(),
        &pre_fix_stderr,
        Some(serve.stderr.as_ref()),
    );
    for expected in [
        "attempt=pre_fix_unguarded_submit",
        "code=runtime_db_error",
        "deletion_stage=job_transaction",
        "phase=callback",
        "deletion_accepted=not_accepted",
        "persistence_certainty=definitely_not_committed",
        "sqlite_code_status=missing",
        "error_category=deletion_execution_unsettled",
        "missing_evidence=no_matching_terminal_evidence",
        "agent_id=reborn-cli",
        "identity_incarnation=1",
        "status=500",
    ] {
        assert!(
            pre_fix_report.contains(expected),
            "pre-fix unguarded delete report missing {expected:?}:\n{pre_fix_report}"
        );
    }

    // 2. Deterministic post-fix control: start the readiness wait while the
    //    intro turn is still held; release the local model ONLY after the wait
    //    observes at least one unsettled poll, proving submission cannot jump
    //    the gun before intro-turn terminal settlement.
    let (unsettled_seen_tx, unsettled_seen_rx) = mpsc::sync_channel::<()>(1);
    let release_handle = local_model.release_handle();
    let releaser = thread::spawn(move || {
        unsettled_seen_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("readiness gate must observe held unsettled intro turn before release");
        release_held_offline_responses(&release_handle);
    });
    let mut unsettled_polls = 0usize;
    wait_for_created_agent_intro_settled_with_observer(
        &mut serve,
        &addr,
        "reborn-cli",
        1,
        &local_model,
        |_| {
            unsettled_polls += 1;
            let _ = unsettled_seen_tx.try_send(());
        },
    );
    releaser.join().expect("join local model releaser");
    assert!(
        unsettled_polls >= 1,
        "readiness gate should block until held intro turn is released and settled"
    );
    assert_eq!(local_model.completed_requests(), 2);

    let deleted = run_offline_attributed_delete_json(
        &home,
        &model_base_url,
        &serve,
        "submit",
        "reborn-cli",
        &envs,
    );
    assert_eq!(deleted["job"]["status"], json!("pending"));
    let mut completed = false;
    for poll_index in 1..=20 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let attempt_label = format!("poll[{poll_index}]");
        let polled = run_offline_attributed_delete_json(
            &home,
            &model_base_url,
            &serve,
            &attempt_label,
            "reborn-cli",
            &envs,
        );
        if polled["job"]["status"] == json!("completed") {
            assert_eq!(polled["identity"]["status"], json!("deleted"));
            completed = true;
            break;
        }
    }
    assert!(completed, "deletion job should complete: {deleted}");

    let recreated = run_offline_json_with_env(
        &home,
        &model_base_url,
        &["agent", "create", "reborn-cli"],
        &envs,
    );
    assert_eq!(recreated["identity"]["status"], json!("active"));
    assert_eq!(recreated["identity"]["incarnation"], json!(2));
    assert_eq!(recreated["receipt"]["created"], json!(true));
    wait_for_created_agent_intro_settled(&mut serve, &addr, "reborn-cli", 2, &local_model);
    assert_eq!(local_model.completed_requests(), 3);
}

#[test]
fn agent_delete_expected_incarnation_rejects_public_target_without_fallback() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);
    let envs = [("HOLON_HTTP_ADDR", addr.as_str())];

    run_json_with_env(&home, &["agent", "create", "main"], &envs);
    run_json_with_env(&home, &["agent", "create", "shared-cli-public"], &envs);

    // `--expected-incarnation` selects the shared safe cleanup admission, so
    // a public self-owned agent is rejected exactly like the `DeleteAgent`
    // tool entry instead of silently falling back to the operator path.
    let (_stdout, stderr) = run_failure_with_env(
        &home,
        &[
            "agent",
            "delete",
            "shared-cli-public",
            "-y",
            "--expected-incarnation",
            "1",
        ],
        &envs,
    );
    assert!(
        stderr.contains("safe cleanup only applies"),
        "expected the shared admission rejection in stderr: {stderr}"
    );

    // `--dry-run` runs read-only safe cleanup preflight without requiring `--yes`
    // and classifies the public target as `not_applicable` without mutation (#5526).
    let preflight = run_json_with_env(
        &home,
        &[
            "agent",
            "delete",
            "shared-cli-public",
            "--expected-incarnation",
            "1",
            "--dry-run",
            "--json",
        ],
        &envs,
    );
    assert_eq!(preflight["ok"], json!(true));
    assert_eq!(preflight["preflight"]["verdict"], json!("not_applicable"));
    assert_eq!(preflight["preflight"]["safe_to_submit"], json!(false));

    // The agent must still exist: no operator-path fallback happened.
    let status =
        run_json_with_env_retrying_busy(&home, &["agent", "get", "shared-cli-public"], &envs);
    assert_eq!(status["identity"]["agent_id"], json!("shared-cli-public"));

    // `--dry-run` without `--expected-incarnation` must propagate lookup errors
    // instead of guessing incarnation=1 and exiting 0 (#5526 review).
    let (_missing_out, missing_err) = run_failure_with_env(
        &home,
        &[
            "agent",
            "delete",
            "does-not-exist-5526",
            "--dry-run",
            "--json",
        ],
        &envs,
    );
    assert!(
        !missing_err.trim().is_empty(),
        "missing target dry-run without --expected-incarnation must report error"
    );

    // Unreachable server must fail closed for both `--dry-run` and `-y`
    // (never guessing incarnation=1 or falling through to operator delete).
    let offline_home = tempfile::tempdir().expect("create offline HOLON_HOME");
    let bad_envs = [("HOLON_HTTP_ADDR", "127.0.0.1:1")];
    let _ = run_failure_with_env(
        &offline_home,
        &["agent", "delete", "shared-cli-public", "--dry-run"],
        &bad_envs,
    );
    let _ = run_failure_with_env(
        &offline_home,
        &["agent", "delete", "shared-cli-public", "-y"],
        &bad_envs,
    );
}

#[test]
fn agent_delete_resume_requires_all_scope_fields() {
    let home = tempfile::tempdir().unwrap();
    let scope = [
        ("--expected-incarnation", "1"),
        ("--deletion-id", "exact-job"),
        ("--execution-root-id", "exact-root"),
    ];
    for (missing, _) in scope {
        let mut args = vec!["agent", "delete", "target", "--resolve", "resume-workspace"];
        for (flag, value) in scope {
            if flag != missing {
                args.extend([flag, value]);
            }
        }
        let output = isolated_holon_command(&home).args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(missing), "{stderr}");
    }
}

#[test]
fn agent_delete_expected_incarnation_conflicts_with_admin_flags() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    // Usage errors fail before any server contact is needed.
    let (_stdout, stderr) = run_failure_with_env(
        &home,
        &[
            "agent",
            "delete",
            "any-agent",
            "-y",
            "--expected-incarnation",
            "1",
            "--archive",
        ],
        &[],
    );
    assert!(
        stderr.contains("cannot be combined"),
        "expected the admin-flag conflict error in stderr: {stderr}"
    );
}

#[test]
fn agent_delete_malformed_caller_declaration_fails_closed() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        // Newlines are not valid header values; the CLI must reject the
        // declaration before any control request leaves the process.
        ("HOLON_CALLER_AGENT_ID", "bad\nagent"),
    ];

    let (stdout, stderr) =
        run_failure_with_env(&home, &["agent", "delete", "caller-fixture", "-y"], &envs);
    assert_eq!(
        listener
            .accept()
            .expect_err("delete must not connect with a malformed caller")
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(stdout.is_empty(), "unexpected stdout: {stdout}");
    assert!(
        stderr.contains("x-holon-caller-agent-id"),
        "expected the malformed caller declaration error in stderr: {stderr}"
    );
}
#[test]
fn agent_rename_reports_detail_json_and_readable_errors() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);
    let envs = [("HOLON_HTTP_ADDR", addr.as_str())];

    // Preserve the legacy-install fixture so `main` remains the configured
    // default while the named-agent rename contract is exercised.
    run_json_with_env(&home, &["agent", "create", "main"], &envs);
    let created = run_json_with_env(&home, &["agent", "create", "rename-one"], &envs);
    assert_eq!(created["identity"]["agent_id"], json!("rename-one"));

    let renamed = run_json_with_env(
        &home,
        &["agent", "rename", "rename-one", "--name", "First Name"],
        &envs,
    );
    assert_eq!(renamed["identity"]["agent_id"], json!("rename-one"));
    assert_eq!(renamed["name"], json!("First Name"));
    assert_eq!(renamed["identity"]["name"], json!("First Name"));
    assert!(
        renamed["display_name"]
            .as_str()
            .is_some_and(|value| value.contains("First Name")),
        "rename should echo the updated agent detail: {renamed}"
    );

    // Display names are labels, not identity: duplicate names no longer
    // conflict, and the relaxed charset accepts branch/PR-like names (#5180).
    run_json_with_env(&home, &["agent", "create", "rename-two"], &envs);
    let duplicate = run_json_with_env(
        &home,
        &["agent", "rename", "rename-two", "--name", "First Name"],
        &envs,
    );
    assert_eq!(duplicate["identity"]["agent_id"], json!("rename-two"));
    assert_eq!(duplicate["identity"]["name"], json!("First Name"));
    let branchy = run_json_with_env(
        &home,
        &[
            "agent",
            "rename",
            "rename-two",
            "--name",
            "feat/runtime: wait fence",
        ],
        &envs,
    );
    assert_eq!(
        branchy["identity"]["name"],
        json!("feat/runtime: wait fence")
    );

    // Agent-mode self resolution: the ambient caller is the rename target.
    let agent_envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "rename-one"),
    ];
    let self_renamed = run_json_with_env(
        &home,
        &["agent", "rename", "--name", "Self Renamed"],
        &agent_envs,
    );
    assert_eq!(self_renamed["identity"]["agent_id"], json!("rename-one"));
    assert_eq!(self_renamed["identity"]["name"], json!("Self Renamed"));
    let self_renamed = run_json_with_env(
        &home,
        &["agent", "rename", "self", "--name", "Explicit Self"],
        &[
            ("HOLON_HTTP_ADDR", addr.as_str()),
            ("HOLON_AGENT_ID", "rename-one"),
        ],
    );
    assert_eq!(self_renamed["identity"]["agent_id"], json!("rename-one"));
    assert_eq!(self_renamed["identity"]["name"], json!("Explicit Self"));

    // The configured default agent is renameable while keeping its stable id.
    let default_renamed = run_json_with_env(
        &home,
        &["agent", "rename", "main", "--name", "Default Renamed"],
        &envs,
    );
    assert_eq!(default_renamed["identity"]["agent_id"], json!("main"));
    assert_eq!(
        default_renamed["identity"]["name"],
        json!("Default Renamed")
    );
}

#[test]
fn agent_model_get_uses_the_dedicated_model_endpoint() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);
    let envs = [("HOLON_HTTP_ADDR", addr.as_str())];

    // The configured default agent and a named agent both exist.
    run_json_with_env(&home, &["agent", "create", "main"], &envs);
    let created = run_json_with_env(&home, &["agent", "create", "model-cli"], &envs);
    assert_eq!(created["receipt"]["created"], json!(true));

    let metrics = || {
        reqwest::blocking::Client::new()
            .get(format!("http://{addr}/api/control/runtime/metrics"))
            .send()
            .expect("fetch runtime metrics")
            .text()
            .expect("read runtime metrics")
    };
    let counter = |body: &str, name: &str| -> u64 {
        body.lines()
            .find(|line| line.starts_with(name) && !line.starts_with(&format!("# {name}")))
            .expect(&format!("metric {name} should be rendered"))
            .rsplit(' ')
            .next()
            .expect("metric value")
            .parse()
            .expect("metric value should be numeric")
    };
    const MODEL_ROUTE: &str = "holon_http_json_agents_agent_id_model_count_total";
    const STATUS_ROUTE: &str = "holon_http_json_agents_agent_id_status_count_total";

    let before = metrics();
    let status_before = counter(&before, STATUS_ROUTE);

    // Real CLI reads: default agent selection and an explicit target.
    let default_model = run_json_with_env(&home, &["agent", "model", "get"], &envs);
    let named_model = run_json_with_env(&home, &["agent", "model", "get", "model-cli"], &envs);

    let after = metrics();
    assert_eq!(
        counter(&after, MODEL_ROUTE),
        counter(&before, MODEL_ROUTE) + 2,
        "both CLI reads should hit the dedicated model endpoint"
    );
    assert_eq!(
        counter(&after, STATUS_ROUTE),
        status_before,
        "model get must not request any full or compact status endpoint"
    );

    // Output stays deep-equal to the full summary `.model` object.
    assert!(default_model["effective_model"].is_string());
    assert!(default_model["resolved_policy"].is_object());
    assert_eq!(
        default_model, named_model,
        "both agents share the runtime default model"
    );
    let summary = fetch_full_agent_status_with_retry(&addr, "main");
    assert_eq!(default_model, summary["model"]);

    // Durable set/clear through the real write surface reads back through the
    // dedicated endpoint.
    let set = run_json_with_env(
        &home,
        &[
            "agent",
            "model",
            "set",
            "openai@default/gpt-5.4",
            "model-cli",
        ],
        &envs,
    );
    assert_eq!(set["ok"], json!(true));
    let overridden = run_json_with_env(&home, &["agent", "model", "get", "model-cli"], &envs);
    assert_eq!(overridden["source"], json!("agent_override"));
    assert_eq!(
        overridden["override_model"],
        json!("openai@default/gpt-5.4")
    );
    let cleared = run_json_with_env(&home, &["agent", "model", "clear", "model-cli"], &envs);
    assert_eq!(cleared["ok"], json!(true));
    let restored = run_json_with_env(&home, &["agent", "model", "get", "model-cli"], &envs);
    assert_eq!(restored["source"], json!("runtime_default"));
    assert!(restored.get("override_model").is_none());
}

#[test]
fn template_catalog_and_show_read_the_api_catalog_without_writing() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let user_home = tempfile::tempdir().expect("create isolated HOME");
    let template_dir = user_home.path().join(".agents/agent_templates/demo");
    std::fs::create_dir_all(&template_dir).expect("create user-global template dir");
    std::fs::write(
        template_dir.join("AGENTS.md"),
        "# Demo agent\n\nDemo deployment notes.\n",
    )
    .expect("write template AGENTS.md");

    let (_serve, addr) = spawn_local_serve_with_env(
        &home,
        &[(
            "HOME",
            user_home
                .path()
                .to_str()
                .expect("temp HOME should be UTF-8"),
        )],
    );
    let envs = [("HOLON_HTTP_ADDR", addr.as_str())];

    let catalog = run_json_with_env(&home, &["template", "catalog"], &envs);
    assert_eq!(catalog["ok"], json!(true));
    let entries = catalog["catalog"]
        .as_array()
        .expect("catalog response should carry an entries array");
    let entry = entries
        .iter()
        .find(|entry| entry["template"] == json!("demo"))
        .expect("user-global template should be listed");
    assert_eq!(entry["source"], json!("user_global"));
    let catalog_id = entry["catalog_id"]
        .as_str()
        .expect("catalog entry should carry a catalog id")
        .to_string();
    assert!(
        entries
            .iter()
            .all(|entry| entry["template"] != json!("holon-default")),
        "hidden builtin holon-default must not be a catalog entry"
    );

    let detail = run_json_with_env(&home, &["template", "show", &catalog_id], &envs);
    assert_eq!(detail["ok"], json!(true));
    assert_eq!(detail["detail"]["catalog_id"], json!(catalog_id));
    assert!(detail["detail"]["agents_md"]
        .as_str()
        .expect("detail should carry AGENTS.md content")
        .contains("Demo deployment notes."));

    // The same detail is reachable through the preferred selector name.
    let by_name = run_json_with_env(&home, &["template", "show", "demo"], &envs);
    assert_eq!(by_name["detail"]["catalog_id"], json!(catalog_id));

    // Read-only failure contract for an unknown id.
    let (stdout, stderr) = run_failure_with_env(&home, &["template", "show", "missing"], &envs);
    assert!(
        stdout.trim().is_empty(),
        "failure output should stay on stderr"
    );
    assert!(
        stderr.contains("not found"),
        "unknown catalog id should report not found: {stderr}"
    );
}

#[test]
fn timer_get_supports_output_formats_http_parity_and_structured_404() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);
    let envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "main"),
    ];
    run_json_with_env(&home, &["agent", "create", "main"], &envs);
    let created = run_json_with_env(
        &home,
        &[
            "timer",
            "create",
            "--after-ms",
            "120000",
            "--title",
            "Display",
            "--instruction",
            "Before",
        ],
        &envs,
    );
    let id = created["id"].as_str().expect("timer ID");
    let response = reqwest::blocking::Client::new()
        .get(format!("http://{addr}/api/agents/main/timers/{id}"))
        .send()
        .expect("fetch timer detail from HTTP");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let http_record: Value = response.json().expect("decode HTTP timer record");
    assert_eq!(http_record["id"], id);

    let auto = run_json_with_env(&home, &["timer", "get", id], &envs);
    assert_eq!(auto, http_record, "auto output should match HTTP");
    let json_output = run_json_with_env(&home, &["timer", "get", id, "--output", "json"], &envs);
    assert_eq!(json_output, http_record, "json output should match HTTP");
    let explicit_agent = run_json_with_env(
        &home,
        &["timer", "get", id, "--agent", "main", "--output", "auto"],
        &envs,
    );
    assert_eq!(explicit_agent, http_record);

    let mut command = isolated_holon_command(&home);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .args(["timer", "get", id, "--output", "text"])
        .output()
        .expect("run holon timer get --output text");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.is_empty(), "stderr should stay empty: {stderr}");
    assert!(stdout.contains(&format!("id: {id}")), "{stdout}");
    assert!(stdout.contains("agent_id: main"), "{stdout}");
    assert!(stdout.contains("status: active"), "{stdout}");
    assert!(stdout.contains("schedule: after 120000ms"), "{stdout}");
    assert!(stdout.contains("next_fire_at: "), "{stdout}");
    assert!(stdout.contains("title: Display"), "{stdout}");
    assert!(stdout.contains("instruction: Before"), "{stdout}");

    let (stdout, stderr) = run_failure_with_env(&home, &["timer", "get", "timer-missing"], &envs);
    assert!(
        stdout.is_empty(),
        "failed get should not emit stdout: {stdout}"
    );
    let error: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("stderr should be structured JSON: {error}\n{stderr}"));
    assert_eq!(error["code"], "timer_not_found");
    assert_eq!(error["retryable"], false);
    assert_eq!(error["details"]["status"], 404);
    assert_eq!(error["details"]["agent_id"], "main");
    assert_eq!(error["details"]["timer_id"], "timer-missing");
    assert!(error["message"]
        .as_str()
        .is_some_and(|message| message.contains("timer-missing")));

    let (stdout, stderr) = run_failure_with_env(
        &home,
        &["timer", "get", "timer-missing", "--output", "text"],
        &envs,
    );
    assert!(stdout.is_empty());
    assert!(stderr.contains("timer-missing"), "{stderr}");

    let malformed = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "main"),
        ("HOLON_CALLER_AGENT_ID", "bad/id"),
        ("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction"),
    ];
    let (stdout, stderr) =
        run_failure_with_env(&home, &["timer", "get", id, "--agent", "main"], &malformed);
    assert!(stdout.is_empty());
    let error: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("stderr should be structured JSON: {error}\n{stderr}"));
    assert_eq!(error["code"], "invalid_caller_context");
    assert_eq!(error["retryable"], false);
    assert!(error["message"]
        .as_str()
        .is_some_and(|message| message.contains("HOLON_CALLER_AGENT_ID")));
}

struct CapturedHttpRequest {
    request_line: String,
    headers: std::collections::BTreeMap<String, String>,
    body: String,
}

fn spawn_one_shot_timer_stub(
    response_body: String,
) -> (String, mpsc::Receiver<CapturedHttpRequest>) {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind timer stub");
    let addr = listener.local_addr().expect("stub addr").to_string();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("accept timer request");
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut header_end = None;
        let mut content_length = 0usize;
        loop {
            match socket.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let end = pos + 4;
                            header_end = Some(end);
                            let header_str = String::from_utf8_lossy(&raw[..pos]);
                            for line in header_str.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw.len() >= end + content_length {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let end = header_end.unwrap_or(raw.len());
        let header_str = String::from_utf8_lossy(&raw[..end.saturating_sub(4)]);
        let mut lines = header_str.lines();
        let request_line = lines.next().unwrap_or_default().to_string();
        let mut headers = std::collections::BTreeMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let body = String::from_utf8_lossy(&raw[end..]).into_owned();
        let _ = tx.send(CapturedHttpRequest {
            request_line,
            headers,
            body,
        });
        let _ = write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
    });
    (addr, rx)
}

fn stub_timer_record(agent_id: &str, timer_id: &str) -> String {
    json!({
        "id": timer_id,
        "agent_id": agent_id,
        "created_at": "2026-12-22T15:00:00Z",
        "duration_ms": 60000,
        "interval_ms": null,
        "repeat": false,
        "status": "active",
        "title": null,
        "instruction": "wake",
        "next_fire_at": "2026-12-22T15:01:00Z",
        "last_fired_at": null,
        "fire_count": 0
    })
    .to_string()
}

#[test]
fn timer_create_at_and_aliases_validate_usage_and_wire_payload() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind nonblocking probe");
    listener.set_nonblocking(true).expect("set nonblocking");
    let unused_addr = listener.local_addr().expect("probe addr").to_string();

    let run_usage_error = |args: &[&str]| {
        let mut cmd = isolated_holon_command(&home);
        cmd.env("HOLON_HTTP_ADDR", &unused_addr);
        cmd.args(args);
        let output = cmd.output().expect("run holon timer create");
        assert_eq!(
            output.status.code(),
            Some(2),
            "expected exit=2 for args={args:?}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stdout.is_empty(),
            "usage error must not emit stdout for args={args:?}"
        );
        assert_eq!(
            listener
                .accept()
                .expect_err("usage error must not connect to daemon")
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    };

    let past_stderr = run_usage_error(&["timer", "create", "--at", "2020-01-01T00:00:00Z"]);
    assert!(
        past_stderr.contains("--at timestamp must be in the future"),
        "{past_stderr}"
    );
    run_usage_error(&["timer", "create", "--at", "not-a-timestamp"]);
    run_usage_error(&[
        "timer",
        "create",
        "--at",
        "2030-01-01T00:00:00Z",
        "--every-ms",
        "5000",
    ]);
    run_usage_error(&[
        "timer",
        "create",
        "--at",
        "2030-01-01T00:00:00Z",
        "--interval-ms",
        "5000",
    ]);
    run_usage_error(&[
        "timer",
        "create",
        "--at",
        "2030-01-01T00:00:00Z",
        "--timezone",
        "UTC",
    ]);
    run_usage_error(&[
        "timer",
        "create",
        "--after-ms",
        "1000",
        "--instruction",
        "a",
        "--reason",
        "b",
    ]);
    run_usage_error(&[
        "timer",
        "create",
        "--after-ms",
        "1000",
        "--reason",
        "a",
        "--summary",
        "b",
    ]);

    let future_at = (chrono::Utc::now() + chrono::Duration::seconds(90)).to_rfc3339();
    let (addr, rx) = spawn_one_shot_timer_stub(stub_timer_record("caller-a", "timer-at"));
    let agent_envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "timer-default"),
        ("HOLON_CALLER_AGENT_ID", "caller-a"),
        ("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction"),
    ];
    let created = run_json_with_env(
        &home,
        &[
            "timer",
            "create",
            "--at",
            &future_at,
            "--reason",
            "Verify health gate",
        ],
        &agent_envs,
    );
    assert_eq!(created["id"], "timer-at");
    let captured = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("capture --at create request");
    assert_eq!(
        captured.request_line,
        "POST /api/control/agents/caller-a/timers HTTP/1.1"
    );
    assert_eq!(
        captured
            .headers
            .get("x-holon-caller-agent-id")
            .map(String::as_str),
        Some("caller-a")
    );
    let body: Value = serde_json::from_str(&captured.body).expect("parse create body");
    let duration_ms = body["duration_ms"].as_u64().expect("duration_ms u64");
    assert!(
        (60_000..=120_000).contains(&duration_ms),
        "unexpected duration_ms={duration_ms}"
    );
    assert_eq!(body["interval_ms"], Value::Null);
    assert_eq!(body["instruction"], "Verify health gate");
    assert_eq!(body["summary"], Value::Null);
    assert_eq!(body["authority_class"], "runtime_instruction");

    let (addr, rx) = spawn_one_shot_timer_stub(stub_timer_record("target-b", "timer-alias"));
    let peer_envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "timer-default"),
        ("HOLON_CALLER_AGENT_ID", "caller-a"),
        ("HOLON_CALLER_AUTHORITY_CLASS", "external_evidence"),
    ];
    run_json_with_env(
        &home,
        &[
            "timer",
            "create",
            "--duration-ms",
            "15000",
            "--interval-ms",
            "30000",
            "--reason",
            "Alias payload",
            "--agent",
            "target-b",
        ],
        &peer_envs,
    );
    let captured = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("capture alias create request");
    assert_eq!(
        captured.request_line,
        "POST /api/control/agents/target-b/timers HTTP/1.1"
    );
    assert_eq!(
        captured
            .headers
            .get("x-holon-caller-agent-id")
            .map(String::as_str),
        Some("caller-a")
    );
    let body: Value = serde_json::from_str(&captured.body).expect("parse alias body");
    assert_eq!(body["duration_ms"], 15000);
    assert_eq!(body["interval_ms"], 30000);
    assert_eq!(body["instruction"], "Alias payload");
    assert_eq!(body["authority_class"], "external_evidence");

    let (addr, rx) = spawn_one_shot_timer_stub(stub_timer_record("timer-default", "timer-op"));
    let op_envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "timer-default"),
    ];
    run_json_with_env(
        &home,
        &[
            "timer",
            "create",
            "--after-ms",
            "10000",
            "--instruction",
            "Op",
        ],
        &op_envs,
    );
    let captured = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("capture operator create request");
    assert_eq!(
        captured.request_line,
        "POST /api/control/agents/timer-default/timers HTTP/1.1"
    );
    assert!(
        !captured.headers.contains_key("x-holon-caller-agent-id"),
        "operator mode must not send caller header"
    );
    let body: Value = serde_json::from_str(&captured.body).expect("parse operator body");
    assert_eq!(body["authority_class"], "operator_instruction");
}

#[test]
fn timer_subcommands_honor_peer_control_plane_routing_and_fail_closed() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);

    let op_envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "timer-default"),
    ];
    let caller_a_envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "timer-default"),
        ("HOLON_CALLER_AGENT_ID", "caller-a"),
        ("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction"),
    ];
    let caller_b_envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "timer-default"),
        ("HOLON_CALLER_AGENT_ID", "target-b"),
        ("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction"),
    ];

    for agent_id in ["timer-default", "caller-a", "target-b"] {
        run_json_with_env(&home, &["agent", "create", agent_id], &op_envs);
    }

    let exercise_lifecycle =
        |label: &str, envs: &[(&str, &str)], explicit_agent: Option<&str>, expected_agent: &str| {
            let mut create_args = vec![
                "timer",
                "create",
                "--after-ms",
                "120000",
                "--title",
                label,
                "--instruction",
                "initial",
            ];
            if let Some(agent) = explicit_agent {
                create_args.extend(["--agent", agent]);
            }
            let created = run_json_with_env(&home, &create_args, envs);
            assert_eq!(created["agent_id"], expected_agent, "case={label} create");
            let id = created["id"].as_str().expect("timer ID").to_string();

            let mut list_args = vec!["timer", "list"];
            if let Some(agent) = explicit_agent {
                list_args.extend(["--agent", agent]);
            }
            let listed = run_json_with_env(&home, &list_args, envs);
            assert!(
                listed
                    .as_array()
                    .expect("timer list")
                    .iter()
                    .any(|item| item["id"] == id && item["agent_id"] == expected_agent),
                "case={label} list missing {id}: {listed}"
            );

            let mut edit_args = vec!["timer", "edit", &id, "--instruction", "updated"];
            if let Some(agent) = explicit_agent {
                edit_args.extend(["--agent", agent]);
            }
            let edited = run_json_with_env(&home, &edit_args, envs);
            assert_eq!(edited["agent_id"], expected_agent, "case={label} edit");
            assert_eq!(edited["instruction"], "updated", "case={label} edit");

            let mut pause_args = vec!["timer", "pause", &id];
            if let Some(agent) = explicit_agent {
                pause_args.extend(["--agent", agent]);
            }
            let paused = run_json_with_env(&home, &pause_args, envs);
            assert_eq!(paused["agent_id"], expected_agent, "case={label} pause");
            assert_eq!(paused["status"], "paused", "case={label} pause");

            let mut resume_args = vec!["timer", "resume", &id];
            if let Some(agent) = explicit_agent {
                resume_args.extend(["--agent", agent]);
            }
            let resumed = run_json_with_env(&home, &resume_args, envs);
            assert_eq!(resumed["agent_id"], expected_agent, "case={label} resume");
            assert_eq!(resumed["status"], "active", "case={label} resume");

            let mut cancel_args = vec!["timer", "cancel", &id];
            if let Some(agent) = explicit_agent {
                cancel_args.extend(["--agent", agent]);
            }
            let cancelled = run_json_with_env(&home, &cancel_args, envs);
            assert_eq!(cancelled["agent_id"], expected_agent, "case={label} cancel");
            assert_eq!(cancelled["status"], "cancelled", "case={label} cancel");
            id
        };

    // Operator mode omitted --agent targets default agent.
    let op_default_id = exercise_lifecycle("op-default", &op_envs, None, "timer-default");

    // Agent mode (caller A) omitted --agent targets caller A, never default.
    let caller_a_self_id = exercise_lifecycle("caller-a-self", &caller_a_envs, None, "caller-a");
    let default_timers = run_json_with_env(&home, &["timer", "list"], &op_envs);
    assert!(
        default_timers
            .as_array()
            .expect("default timers")
            .iter()
            .any(|item| item["id"] == op_default_id)
            && !default_timers
                .as_array()
                .expect("default timers")
                .iter()
                .any(|item| item["id"] == caller_a_self_id),
        "caller A omitted --agent must not leak into default agent: {default_timers}"
    );

    // Peer control-plane matrix: explicit target B with no declaration, caller A, and caller B.
    exercise_lifecycle("op-target-b", &op_envs, Some("target-b"), "target-b");
    exercise_lifecycle(
        "caller-a-target-b",
        &caller_a_envs,
        Some("target-b"),
        "target-b",
    );
    exercise_lifecycle(
        "caller-b-target-b",
        &caller_b_envs,
        Some("target-b"),
        "target-b",
    );

    // Verify caller provenance header is forwarded on list/edit/pause/resume/cancel.
    // Use a separate HOLON_HOME without a live Unix socket so LocalClient uses HOLON_HTTP_ADDR.
    let stub_home = tempfile::tempdir().expect("create isolated stub HOLON_HOME");
    for (args, expected_request, response_body) in [
        (
            vec!["timer", "list", "--agent", "target-b"],
            "GET /api/agents/target-b/timers?limit=50 HTTP/1.1",
            "[]".to_string(),
        ),
        (
            vec![
                "timer", "edit", "timer-1", "--agent", "target-b", "--title", "New",
            ],
            "PATCH /api/control/agents/target-b/timers/timer-1 HTTP/1.1",
            stub_timer_record("target-b", "timer-1"),
        ),
        (
            vec!["timer", "pause", "timer-1", "--agent", "target-b"],
            "POST /api/control/agents/target-b/timers/timer-1/pause HTTP/1.1",
            stub_timer_record("target-b", "timer-1"),
        ),
        (
            vec!["timer", "resume", "timer-1", "--agent", "target-b"],
            "POST /api/control/agents/target-b/timers/timer-1/resume HTTP/1.1",
            stub_timer_record("target-b", "timer-1"),
        ),
        (
            vec!["timer", "cancel", "timer-1", "--agent", "target-b"],
            "POST /api/control/agents/target-b/timers/timer-1/cancel HTTP/1.1",
            stub_timer_record("target-b", "timer-1"),
        ),
    ] {
        let (stub_addr, rx) = spawn_one_shot_timer_stub(response_body);
        let stub_envs = [
            ("HOLON_HTTP_ADDR", stub_addr.as_str()),
            ("HOLON_AGENT_ID", "timer-default"),
            ("HOLON_CALLER_AGENT_ID", "caller-a"),
            ("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction"),
        ];
        run_json_with_env(&stub_home, &args, &stub_envs);
        let captured = rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|err| panic!("capture request for {args:?}: {err}"));
        assert_eq!(captured.request_line, expected_request, "args={args:?}");
        assert_eq!(
            captured
                .headers
                .get("x-holon-caller-agent-id")
                .map(String::as_str),
            Some("caller-a"),
            "args={args:?}"
        );
    }

    // Malformed HOLON_CALLER_* must fail closed before any request leaves the CLI.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fail-closed probe");
    probe.set_nonblocking(true).expect("set nonblocking");
    let probe_addr = probe.local_addr().expect("probe addr").to_string();
    let malformed_cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        (
            "invalid_agent_id",
            vec![
                ("HOLON_HTTP_ADDR", probe_addr.as_str()),
                ("HOLON_AGENT_ID", "timer-default"),
                ("HOLON_CALLER_AGENT_ID", "bad/id"),
                ("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction"),
            ],
        ),
        (
            "missing_authority_class",
            vec![
                ("HOLON_HTTP_ADDR", probe_addr.as_str()),
                ("HOLON_AGENT_ID", "timer-default"),
                ("HOLON_CALLER_AGENT_ID", "caller-a"),
            ],
        ),
        (
            "invalid_authority_class",
            vec![
                ("HOLON_HTTP_ADDR", probe_addr.as_str()),
                ("HOLON_AGENT_ID", "timer-default"),
                ("HOLON_CALLER_AGENT_ID", "caller-a"),
                ("HOLON_CALLER_AUTHORITY_CLASS", "bogus_authority"),
            ],
        ),
    ];
    let subcommands: &[&[&str]] = &[
        &[
            "timer",
            "create",
            "--after-ms",
            "1000",
            "--agent",
            "target-b",
        ],
        &["timer", "list", "--agent", "target-b"],
        &[
            "timer", "edit", "timer-1", "--title", "New", "--agent", "target-b",
        ],
        &["timer", "pause", "timer-1", "--agent", "target-b"],
        &["timer", "resume", "timer-1", "--agent", "target-b"],
        &["timer", "cancel", "timer-1", "--agent", "target-b"],
    ];
    for (case_name, envs) in &malformed_cases {
        for args in subcommands {
            let (stdout, stderr) = run_failure_with_env(&stub_home, args, envs);
            assert!(
                stdout.is_empty(),
                "case={case_name} args={args:?} emitted stdout: {stdout}"
            );
            assert!(
                !stderr.trim().is_empty(),
                "case={case_name} args={args:?} missing stderr diagnostic"
            );
            assert_eq!(
                probe
                    .accept()
                    .expect_err("malformed caller context must fail before connecting")
                    .kind(),
                std::io::ErrorKind::WouldBlock,
                "case={case_name} args={args:?} attempted HTTP request"
            );
        }
    }
}

#[test]
fn memory_commands_support_output_formats_http_parity_and_structured_errors() {
    let _serve_guard = serve_test_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let (_serve, addr) = spawn_local_serve(&home);
    let envs = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "main"),
    ];
    run_json_with_env(&home, &["agent", "create", "main"], &envs);

    let query = "issue5424 memory cli sentinel";
    let http_search = |body: Value| -> Value {
        let response = reqwest::blocking::Client::new()
            .post(format!("http://{addr}/api/search"))
            .json(&body)
            .send()
            .expect("POST /api/search");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        response.json().expect("decode search response")
    };

    fn assert_search_payload_shape(payload: &Value) {
        let object = payload
            .as_object()
            .unwrap_or_else(|| panic!("search payload should be an object: {payload}"));
        assert!(
            object.get("query").is_some_and(Value::is_string),
            "{payload}"
        );
        assert!(object.get("limit").is_some_and(Value::is_u64), "{payload}");
        assert!(
            object.get("results").is_some_and(Value::is_array),
            "{payload}"
        );
        assert!(
            object.get("index_status_by_agent").is_none(),
            "single-agent search should omit index_status_by_agent: {payload}"
        );
        let index_status = object
            .get("index_status")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("search payload should include index_status: {payload}"));
        let freshness = index_status
            .get("freshness")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("index_status.freshness should be a string: {payload}"));
        assert!(
            matches!(freshness, "fresh" | "stale" | "missing"),
            "index_status.freshness should be fresh, stale, or missing: {payload}"
        );
        let cursor = index_status
            .get("cursor")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| panic!("index_status.cursor should be an integer: {payload}"));
        let high_watermark = index_status
            .get("high_watermark")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| {
                panic!("index_status.high_watermark should be an integer: {payload}")
            });
        let lag = index_status
            .get("lag")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| panic!("index_status.lag should be an integer: {payload}"));
        assert!(
            cursor >= 0 && high_watermark >= 0 && cursor <= high_watermark,
            "index_status cursor/high_watermark invariant violated: {payload}"
        );
        assert_eq!(
            lag,
            high_watermark - cursor,
            "index_status.lag should equal high_watermark - cursor: {payload}"
        );
        for field in ["pending_count", "oldest_pending_age_ms"] {
            if let Some(value) = index_status.get(field) {
                assert!(
                    value.as_i64().is_some_and(|n| n >= 0),
                    "index_status.{field} should be a non-negative integer: {payload}"
                );
            }
        }
        for field in [
            "indexing_needed",
            "results_may_be_incomplete",
            "consumption_was_limited",
        ] {
            if let Some(value) = index_status.get(field) {
                assert!(
                    value.is_boolean(),
                    "index_status.{field} should be a boolean: {payload}"
                );
            }
        }
        for field in ["skipped_error_count", "rebuild_documents_processed"] {
            if let Some(value) = index_status.get(field) {
                assert!(
                    value.is_u64(),
                    "index_status.{field} should be an unsigned integer: {payload}"
                );
            }
        }
        for field in [
            "last_indexed_at",
            "rebuild_phase",
            "rebuild_started_at",
            "rebuild_last_progress_at",
        ] {
            if let Some(value) = index_status.get(field) {
                assert!(
                    value.is_string(),
                    "index_status.{field} should be a string: {payload}"
                );
            }
        }
        if let Some(value) = index_status.get("stale_reasons") {
            assert!(
                value
                    .as_array()
                    .is_some_and(|reasons| reasons.iter().all(Value::is_string)),
                "index_status.stale_reasons should be an array of strings: {payload}"
            );
        }
        match freshness {
            "fresh" => {
                assert_eq!(lag, 0, "fresh index_status should have zero lag: {payload}");
                for field in [
                    "pending_count",
                    "indexing_needed",
                    "results_may_be_incomplete",
                ] {
                    assert!(
                        index_status.get(field).is_none(),
                        "fresh index_status should omit {field}: {payload}"
                    );
                }
            }
            "stale" => {
                assert_eq!(
                    index_status.get("indexing_needed"),
                    Some(&Value::Bool(true)),
                    "stale index_status should report indexing_needed=true: {payload}"
                );
                assert_eq!(
                    index_status.get("results_may_be_incomplete"),
                    Some(&Value::Bool(true)),
                    "stale index_status should report results_may_be_incomplete=true: {payload}"
                );
                assert!(
                    index_status
                        .get("stale_reasons")
                        .and_then(Value::as_array)
                        .is_some_and(|reasons| !reasons.is_empty()),
                    "stale index_status should include non-empty stale_reasons: {payload}"
                );
            }
            _ => {}
        }
    }

    /// Project a search result onto the fields that are stable across the
    /// independent HTTP and CLI snapshots.
    ///
    /// `score` is the Schema v3 non-negative weighted composite relevance score
    /// (`(-bm25).max(0.0) * phase_weight * source_weight * recency_decay`):
    /// its BM25 component depends on whole-corpus statistics, so background
    /// writes between the two requests can shift it without changing which
    /// documents match or their order. Compare every other field strictly and
    /// assert `score` only through finite/non-negative and descending-order
    /// invariants.
    fn stable_result_fields(label: &str, side: &str, result: &Value) -> Value {
        let object = result
            .as_object()
            .unwrap_or_else(|| panic!("{label} {side} result should be an object: {result}"));
        let mut stable = serde_json::Map::new();
        for (key, value) in object {
            if key == "score" {
                continue;
            }
            stable.insert(key.clone(), value.clone());
        }
        Value::Object(stable)
    }

    fn assert_score_invariants(label: &str, side: &str, results: &[Value]) {
        let scores = results
            .iter()
            .map(|result| {
                let score = result["score"]
                    .as_f64()
                    .unwrap_or_else(|| panic!("{label} {side} score should be a number: {result}"));
                assert!(
                    score.is_finite() && score >= 0.0,
                    "{label} {side} score should be finite and non-negative: {result}"
                );
                score
            })
            .collect::<Vec<_>>();
        // Schema v3 returns higher-is-better weighted composite relevance
        // scores and orders by `score DESC, updated_at DESC, document_key ASC`.
        assert!(
            scores.windows(2).all(|pair| pair[0] >= pair[1]),
            "{label} {side} scores should be in descending relevance order: {results:?}"
        );
    }

    fn assert_results_parity(label: &str, cli: &Value, http: &Value) {
        let cli_results = cli["results"]
            .as_array()
            .expect("validated cli search results array");
        let http_results = http["results"]
            .as_array()
            .expect("validated http search results array");
        let cli_stable = cli_results
            .iter()
            .map(|result| stable_result_fields(label, "cli", result))
            .collect::<Vec<_>>();
        let http_stable = http_results
            .iter()
            .map(|result| stable_result_fields(label, "http", result))
            .collect::<Vec<_>>();
        assert_eq!(
            cli_stable, http_stable,
            "{label} stable result fields should match HTTP (count, order, and non-score fields)"
        );
        assert_score_invariants(label, "cli", cli_results);
        assert_score_invariants(label, "http", http_results);
    }

    // Wait until the background index is built and observed fresh once before
    // sampling. Dynamic `index_status` fields can still advance between the
    // HTTP and CLI requests as background outbox events arrive, so parity checks
    // compare stable fields strictly and validate `index_status` invariants on
    // each side independently.
    let stable_http_search = |body: Value| -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let payload = http_search(body.clone());
            assert_search_payload_shape(&payload);
            if payload["index_status"]["freshness"] == "fresh" {
                return payload;
            }
            assert!(
                Instant::now() < deadline,
                "memory index did not settle within 30s; last payload: {payload}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    };

    let assert_parity = |label: &str, cli: &Value, http: &Value| {
        assert_search_payload_shape(cli);
        assert_search_payload_shape(http);
        for (side, payload) in [("cli", cli), ("http", http)] {
            let freshness = payload["index_status"]["freshness"]
                .as_str()
                .expect("validated freshness string");
            assert!(
                matches!(freshness, "fresh" | "stale"),
                "{label} {side} index_status.freshness should be fresh or stale after index build: {payload}"
            );
        }
        let cli_keys: std::collections::BTreeSet<&str> = cli
            .as_object()
            .expect("validated cli search object")
            .keys()
            .map(String::as_str)
            .collect();
        let http_keys: std::collections::BTreeSet<&str> = http
            .as_object()
            .expect("validated http search object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            cli_keys, http_keys,
            "{label} output top-level keys should match HTTP"
        );
        assert_eq!(
            cli["query"], http["query"],
            "{label} query should match HTTP"
        );
        assert_eq!(
            cli["limit"], http["limit"],
            "{label} limit should match HTTP"
        );
        assert_results_parity(label, cli, http);
    };

    let http_default = stable_http_search(json!({"query": query}));
    let cli_auto = run_json_with_env(&home, &["memory", "search", query], &envs);
    assert_parity("auto", &cli_auto, &http_default);
    let cli_json = run_json_with_env(
        &home,
        &["memory", "search", query, "--output", "json"],
        &envs,
    );
    assert_parity("json", &cli_json, &http_default);
    assert!(cli_auto.get("results").is_some());
    assert!(cli_auto
        .get("index_status")
        .and_then(Value::as_object)
        .is_some());
    assert!(cli_auto.get("index_status_by_agent").is_none());

    let http_agent = stable_http_search(json!({"query": query, "agent_ids": ["main"]}));
    let cli_agent = run_json_with_env(
        &home,
        &["memory", "search", query, "--agent", "main"],
        &envs,
    );
    assert_parity("agent filter", &cli_agent, &http_agent);

    let mut command = isolated_holon_command(&home);
    for (key, value) in envs {
        command.env(key, value);
    }
    let all_agents = command
        .args(["memory", "search", query, "--all-agents"])
        .output()
        .expect("run holon memory search --all-agents");
    assert_eq!(all_agents.status.code(), Some(2));
    assert!(all_agents.stdout.is_empty());
    assert!(String::from_utf8_lossy(&all_agents.stderr).contains("--all-agents"));

    let http_filtered = stable_http_search(json!({
        "query": query,
        "agent_ids": ["main"],
        "types": ["message"],
        "limit": 5,
        "include_all_workspaces": true
    }));
    let cli_filtered = run_json_with_env(
        &home,
        &[
            "memory",
            "search",
            query,
            "--agent",
            "main",
            "--type",
            "message",
            "--limit",
            "5",
            "--include-all-workspaces",
        ],
        &envs,
    );
    assert_parity("filtered", &cli_filtered, &http_filtered);
    assert_eq!(cli_filtered["limit"], 5);

    let mut command = isolated_holon_command(&home);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .args(["memory", "search", query, "--output", "text"])
        .output()
        .expect("run holon memory search --output text");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.is_empty(), "stderr should stay empty: {stderr}");
    assert!(stdout.contains(&format!("query: {query}")), "{stdout}");
    assert!(stdout.contains("results: "), "{stdout}");
    assert!(stdout.contains("index_status: "), "{stdout}");

    let (stdout, stderr) = run_failure_with_env(&home, &["memory", "search", "   "], &envs);
    assert!(stdout.is_empty(), "stdout should stay empty: {stdout}");
    let error: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("stderr should be structured JSON: {error}\n{stderr}"));
    assert_eq!(error["code"], "bad_request");
    assert_eq!(error["retryable"], false);

    let missing_ref = "message:msg-memory-cli-missing-5424";
    let (stdout, stderr) = run_failure_with_env(&home, &["memory", "get", missing_ref], &envs);
    assert!(
        stdout.is_empty(),
        "failed get should not emit stdout: {stdout}"
    );
    let error: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("stderr should be structured JSON: {error}\n{stderr}"));
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["retryable"], false);
    assert_eq!(error["details"]["status"], 404);
    assert_eq!(error["details"]["path"], "/api/memory/get");
    assert!(error["message"]
        .as_str()
        .is_some_and(|message| message.contains(missing_ref)));

    let mut command = isolated_holon_command(&home);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .args(["memory", "get", missing_ref, "--output", "text"])
        .output()
        .expect("run holon memory get --output text");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains(missing_ref));

    for max_chars in ["0", "50001"] {
        let mut command = isolated_holon_command(&home);
        for (key, value) in envs {
            command.env(key, value);
        }
        let output = command
            .args(["memory", "get", missing_ref, "--max-chars", max_chars])
            .output()
            .expect("run holon memory get with invalid max-chars");
        assert_eq!(output.status.code(), Some(2), "max_chars={max_chars}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("1") && stderr.contains("50000"),
            "max_chars={max_chars}: {stderr}"
        );
    }

    for max_chars in ["1", "50000"] {
        let mut command = isolated_holon_command(&home);
        for (key, value) in envs {
            command.env(key, value);
        }
        let output = command
            .args(["memory", "get", missing_ref, "--max-chars", max_chars])
            .output()
            .expect("run holon memory get with valid max-chars");
        assert_eq!(output.status.code(), Some(1), "max_chars={max_chars}");
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_str(String::from_utf8_lossy(&output.stderr).trim())
            .unwrap_or_else(|error| panic!("max_chars={max_chars}: {error}"));
        assert_eq!(error["code"], "not_found", "max_chars={max_chars}");
        assert_eq!(error["details"]["status"], 404, "max_chars={max_chars}");
    }

    let (stdout, stderr) = run_failure_with_env(
        &home,
        &["memory", "get", missing_ref, "--agent", "missing-agent"],
        &envs,
    );
    assert!(stdout.is_empty());
    let error: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("stderr should be structured JSON: {error}\n{stderr}"));
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["details"]["status"], 404);
    assert!(error["message"]
        .as_str()
        .is_some_and(|message| message.contains("missing-agent")));

    let malformed = [
        ("HOLON_HTTP_ADDR", addr.as_str()),
        ("HOLON_AGENT_ID", "main"),
        ("HOLON_CALLER_AGENT_ID", "bad/id"),
        ("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction"),
    ];
    for args in [
        vec!["memory", "search", query, "--agent", "main"],
        vec!["memory", "get", missing_ref],
        vec!["memory", "get", missing_ref, "--agent", "main"],
    ] {
        let (stdout, stderr) = run_failure_with_env(&home, &args, &malformed);
        assert!(stdout.is_empty());
        let error: Value = serde_json::from_str(stderr.trim())
            .unwrap_or_else(|error| panic!("stderr should be structured JSON: {error}\n{stderr}"));
        assert_eq!(error["code"], "invalid_caller_context", "args={args:?}");
        assert_eq!(error["retryable"], false, "args={args:?}");
        assert!(error["message"]
            .as_str()
            .is_some_and(|message| message.contains("HOLON_CALLER_AGENT_ID")));
    }
}

// ---------------------------------------------------------------------------
// #5646 phase two: `models-dev refresh|validate --json`
// ---------------------------------------------------------------------------

/// One-shot snapshot stub: answers a single request with `status` and `body`,
/// then closes the connection. The refresh tests never reach upstream network.
fn serve_snapshot_once(status: u16, body: String) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind snapshot stub");
    let url = format!(
        "http://{}/api.json",
        listener.local_addr().expect("snapshot stub address")
    );
    thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("snapshot request");
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            match socket.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => request.extend_from_slice(&chunk[..read]),
            }
        }
        let _ = write!(
            socket,
            "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    url
}

/// A loopback port with no listener, for an unreachable upstream.
fn closed_loopback_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind closed port probe");
    listener
        .local_addr()
        .expect("closed port probe address")
        .port()
}

/// `models-dev refresh --url` uses the default HTTP client, which honors
/// proxy environment variables; the snapshot stub is always loopback.
fn loopback_holon_command(home: &tempfile::TempDir) -> Command {
    let mut command = isolated_holon_command(home);
    for key in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        command.env_remove(key);
    }
    command
}

struct ModelsDevFixture {
    output: tempfile::TempDir,
    input_dir: PathBuf,
    supplement_copy: PathBuf,
    snapshot: Value,
}

/// The checked-in inputs plus a scratch output directory, so a refresh never
/// rewrites repository files.
fn models_dev_fixture() -> ModelsDevFixture {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = tempfile::tempdir().expect("create models.dev output directory");
    let supplement_copy = output.path().join("supplemental_catalog.json");
    std::fs::copy(
        repo.join("crates/holon-model-catalog/data/supplemental_catalog.json"),
        &supplement_copy,
    )
    .expect("copy the supplement under test");
    let snapshot = serde_json::from_slice(
        &std::fs::read(repo.join("models.dev/snapshot.json")).expect("read checked-in snapshot"),
    )
    .expect("checked-in snapshot is JSON");
    ModelsDevFixture {
        output,
        input_dir: repo.join("models.dev"),
        supplement_copy,
        snapshot,
    }
}

fn utf8_path(path: &std::path::Path) -> String {
    path.to_str().expect("UTF-8 fixture path").to_owned()
}

#[test]
fn models_dev_validate_json_is_one_object_with_structured_warnings() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let fixture = models_dev_fixture();
    let input_dir = utf8_path(&fixture.input_dir);
    let leading = run_json(
        &home,
        &[
            "--json",
            "models-dev",
            "validate",
            "--input-dir",
            &input_dir,
        ],
    );
    let trailing = run_json(
        &home,
        &[
            "models-dev",
            "validate",
            "--input-dir",
            &input_dir,
            "--json",
        ],
    );
    assert_eq!(
        leading, trailing,
        "leading and trailing --json name the same request"
    );

    let mut keys: Vec<&str> = leading
        .as_object()
        .expect("validate reports one result object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "artifact_model_count",
            "mapped_providers",
            "stale_mappings",
            "supplement_model_count",
            "unmapped_upstream_providers",
            "valid",
            "warnings",
        ]
    );
    assert_eq!(leading["valid"], json!(true));
    assert!(leading["artifact_model_count"]
        .as_u64()
        .is_some_and(|count| count > 0));
    let warnings = leading["warnings"]
        .as_array()
        .expect("warnings is always an array");
    assert_eq!(
        leading["stale_mappings"],
        json!(warnings.len()),
        "every stale mapping is reported as a warning"
    );
    for warning in warnings {
        assert_eq!(warning["code"], json!("stale_mapping"));
        assert!(warning["models_dev_id"].is_string());
        assert!(warning["holon_provider_id"].is_string());
    }

    // Without `--json` the human summary is unchanged and stdout stays text.
    let output = isolated_holon_command(&home)
        .args(["models-dev", "validate", "--input-dir", &input_dir])
        .output()
        .expect("run holon models-dev validate");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.starts_with("Artifact valid ("), "{stdout}");
}

#[test]
fn models_dev_refresh_json_reports_stale_mappings_as_warnings() {
    use holon::model_catalog::models_dev::{
        supplement::AUTO_SUPPLEMENT_PROVIDERS, ProviderMapping,
    };

    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let fixture = models_dev_fixture();
    let output_dir = utf8_path(&fixture.output.path().join("models.dev"));
    let supplement = utf8_path(&fixture.supplement_copy);
    let refresh = |url: &str| {
        let args = [
            "models-dev",
            "refresh",
            "--json",
            "--url",
            url,
            "--output-dir",
            &output_dir,
            "--supplement-path",
            &supplement,
        ];
        let output = loopback_holon_command(&home)
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("run holon {args:?}: {error}"));
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(0),
            "holon {args:?} failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        // Progress is a diagnostic: stdout holds only the result object.
        assert!(
            stderr.contains("Fetching models.dev snapshot"),
            "progress belongs on stderr: {stderr}"
        );
        serde_json::from_str::<Value>(&stdout).unwrap_or_else(|error| {
            panic!("stdout should be one JSON object for {args:?}: {error}\n{stdout}")
        })
    };

    // The checked-in snapshot is the upstream shape: the top-level object
    // maps provider IDs to providers. Its stale count is the baseline, so the
    // test does not depend on which mappings an upstream refresh retires.
    let current = refresh(&serve_snapshot_once(200, fixture.snapshot.to_string()));
    assert_eq!(current["valid"], json!(true), "{current}");
    let baseline_stale = current["stale_mappings"]
        .as_u64()
        .expect("stale_mappings is a count");
    let current_warnings = current["warnings"]
        .as_array()
        .expect("warnings is always an array");
    assert_eq!(current_warnings.len() as u64, baseline_stale, "{current}");

    // A stale mapping is a dead Holon mapping, not a failed generation.
    // Drop a mapped provider that the supplement does not draft from: a
    // retained supplement model losing its upstream provider fails the
    // refresh for a different reason.
    let stale = ProviderMapping::default_mappings()
        .iter()
        .map(|mapping| mapping.models_dev_id.as_str())
        .find(|id| fixture.snapshot.get(*id).is_some() && !AUTO_SUPPLEMENT_PROVIDERS.contains(id))
        .expect("a mapped provider outside the supplement allowlist")
        .to_owned();
    let mut snapshot = fixture.snapshot.clone();
    assert!(
        snapshot
            .as_object_mut()
            .expect("snapshot providers")
            .remove(stale.as_str())
            .is_some(),
        "{stale} is in the checked-in snapshot"
    );
    let value = refresh(&serve_snapshot_once(200, snapshot.to_string()));
    assert_eq!(value["valid"], json!(true), "{value}");
    assert_eq!(
        value["stale_mappings"],
        json!(baseline_stale + 1),
        "{value}"
    );
    let warnings = value["warnings"]
        .as_array()
        .expect("warnings is always an array");
    assert_eq!(warnings.len() as u64, baseline_stale + 1, "{value}");
    assert!(warnings
        .iter()
        .all(|warning| warning["code"] == json!("stale_mapping")));
    let warning = warnings
        .iter()
        .find(|warning| warning["models_dev_id"] == json!(stale))
        .unwrap_or_else(|| panic!("the removed provider is reported: {value}"));
    assert!(warning["holon_provider_id"].is_string());
    assert_eq!(
        value["paths"]["artifact"],
        json!(fixture
            .output
            .path()
            .join("models.dev")
            .join("artifact.json")),
        "generated files land in the requested output directory"
    );
}

#[test]
fn models_dev_json_failures_exit_non_zero_without_a_partial_result() {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let fixture = models_dev_fixture();
    let empty_input = tempfile::tempdir().expect("create empty models.dev input");
    let validate = isolated_holon_command(&home)
        .args([
            "models-dev",
            "validate",
            "--json",
            "--input-dir",
            &utf8_path(empty_input.path()),
        ])
        .output()
        .expect("run holon models-dev validate");
    assert_eq!(validate.status.code(), Some(1));
    assert!(
        validate.stdout.is_empty(),
        "a failed validation must not print a result: {}",
        String::from_utf8_lossy(&validate.stdout)
    );

    let output_dir = utf8_path(&fixture.output.path().join("models.dev"));
    let supplement = utf8_path(&fixture.supplement_copy);
    let url = format!("http://127.0.0.1:{}/api.json", closed_loopback_port());
    let refresh = loopback_holon_command(&home)
        .args([
            "models-dev",
            "refresh",
            "--json",
            "--url",
            &url,
            "--output-dir",
            &output_dir,
            "--supplement-path",
            &supplement,
        ])
        .output()
        .expect("run holon models-dev refresh");
    assert_eq!(refresh.status.code(), Some(1));
    assert!(
        refresh.stdout.is_empty(),
        "a failed refresh must not print a result: {}",
        String::from_utf8_lossy(&refresh.stdout)
    );
    let canonical = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/holon-model-catalog/data/supplemental_catalog.json"),
    )
    .expect("read canonical supplement");
    assert_eq!(
        std::fs::read(&fixture.supplement_copy).expect("read supplement copy"),
        canonical,
        "a failed refresh leaves the supplement untouched"
    );
}

#[test]
fn agent_delete_cli_attribution_tags_submit_and_poll_and_isolates_request_id() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock server");
    let addr = listener.local_addr().unwrap().to_string();

    // Scripted HTTP sequence for three CLI invocations:
    // 1. Call 1 (`submit` failure): GET /detail -> 200 public agent, DELETE -> 500 pre-commit rollback
    //    (missing SQLite numeric code, poisoned raw error text).
    // 2. Call 2 (`submit` success): GET /detail -> 200 public agent, DELETE -> 200 pending job.
    // 3. Call 3 (`poll[1]` failure): GET /detail -> 200 deleting agent, DELETE -> 500 read_after_submit
    //    (SQLite code 1, deletion_accepted=accepted, request_id=req_poll_target_02).
    let public_detail = json!({
        "identity": {
            "agent_id": "reborn-cli",
            "status": "active",
            "is_default_agent": false,
            "incarnation": 1
        },
        "display_name": "reborn-cli",
        "created_at": "2027-01-02T08:00:00Z",
        "updated_at": "2027-01-02T08:00:00Z",
        "canonical_relations": {
            "agent_id": "reborn-cli",
            "identity_lifecycle": "active",
            "lifecycle_fence": "open",
            "resolution": "resolved",
            "sources": {}
        }
    })
    .to_string();
    serde_json::from_str::<holon::types::AgentDetail>(&public_detail)
        .expect("public_detail fixture must match AgentDetail schema");
    let pending_delete = json!({
        "ok": true,
        "created": true,
        "outcome": "accepted",
        "identity": {
            "agent_id": "reborn-cli",
            "status": "deleting",
            "is_default_agent": false,
            "incarnation": 1
        },
        "job": {
            "deletion_id": "del_cli_attr_1",
            "agent_id": "reborn-cli",
            "mode": "delete",
            "status": "pending",
            "phase": "fence",
            "requested_by": "authenticated_operator_control",
            "expected_identity_revision": 1,
            "cascade_supervised_children": false,
            "attempts": 0,
            "created_at": "2027-01-02T08:00:01Z",
            "updated_at": "2027-01-02T08:00:01Z"
        }
    })
    .to_string();
    serde_json::from_str::<holon::client::wire::AgentDeletionResponse>(&pending_delete)
        .expect("pending_delete fixture must match AgentDeletionResponse schema");
    let submit_500 = json!({
        "ok": false,
        "error": "SELECT * FROM agent_deletion_jobs WHERE db='/secret/submit.db' Bearer sk-submit-99",
        "code": "runtime_db_error",
        "domain": "storage",
        "retryable": false,
        "context": {
            "actor": "control_request",
            "agent_id": "reborn-cli",
            "operation": "agent_deletion.job_transaction",
            "deletion_stage": "job_transaction",
            "phase": "callback",
            "deletion_accepted": "not_accepted",
            "persistence_certainty": "definitely_not_committed",
            "sqlite_code_status": "missing",
            "error_category": "deletion_execution_unsettled",
            "missing_evidence": "no_matching_terminal_evidence"
        }
    })
    .to_string();
    let poll_500 = json!({
        "ok": false,
        "error": "SELECT * FROM deletion_resources WHERE db='/secret/poll.db' Bearer sk-poll-99",
        "code": "runtime_db_error",
        "domain": "storage",
        "retryable": false,
        "context": {
            "actor": "control_request",
            "agent_id": "reborn-cli",
            "operation": "deletion_response.resource_counts",
            "deletion_stage": "read_after_submit",
            "phase": "read_after_submit",
            "deletion_accepted": "accepted",
            "deletion_id": "del_cli_attr_1",
            "deletion_job_created": "false",
            "persistence_certainty": "unknown",
            "sqlite_code": "1",
            "sqlite_extended_code": "1",
            "sqlite_code_status": "present",
            "error_category": "sqlite_failure"
        }
    })
    .to_string();
    let detail_preflight_500 = json!({
        "ok": false,
        "error": "SELECT * FROM agent_identities WHERE db='/secret/preflight.db' Bearer sk-pre-99",
        "code": "SELECT * FROM /secret/code.db Bearer:sk-code-99",
        "domain": "storage",
        "retryable": false
    })
    .to_string();

    let responses = vec![
        (200u16, "req_detail_01", public_detail.clone()),
        (500u16, "req_submit_target_01", submit_500),
        (200u16, "req_detail_02", public_detail.clone()),
        (200u16, "req_submit_ok_02", pending_delete),
        (200u16, "req_detail_03", public_detail),
        (500u16, "req_poll_target_02", poll_500),
        (500u16, "req_detail_fail_04", detail_preflight_500),
    ];

    let server_thread = thread::spawn(move || {
        for (status, req_id, body) in responses {
            let (mut stream, _) = listener.accept().expect("accept CLI HTTP connection");
            let mut buf = [0u8; 4096];
            let mut total = Vec::new();
            loop {
                let n = stream.read(&mut buf).expect("read request");
                if n == 0 {
                    break;
                }
                total.extend_from_slice(&buf[..n]);
                if let Some(hdr_end) = total.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&total[..hdr_end]);
                    let content_len = hdr
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if total.len() >= hdr_end + 4 + content_len {
                        break;
                    }
                }
            }
            let reason = if status == 200 {
                "OK"
            } else {
                "Internal Server Error"
            };
            let reply = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nx-request-id: {req_id}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).expect("write response");
        }
    });

    let envs = [("HOLON_HTTP_ADDR", addr.as_str())];
    let live_capture = LiveStderrCapture::default();
    // Push unrelated background coordinator error AND an unrelated request's 5xx log line
    // AFTER our target request lines to verify attribution never grabs the latest unrelated line.
    live_capture.push_line(
        "2027-01-02T08:10:00Z ERROR holon::http: HTTP 5xx response request_id=req_submit_target_01 method=DELETE route=\"/api/control/agents/{agent_id}\" status=500 stage=job_transaction domain=storage reason_code=runtime_db_error retryable=false commit_state=definitely_not_committed agent_id=reborn-cli identity_incarnation=1"
            .into(),
    );
    live_capture.push_line(
        "\u{1b}[31mERROR\u{1b}[0m holon::http: HTTP 5xx response \u{1b}[3mrequest_id\u{1b}[0m=req_poll_target_02 method=DELETE route=\"/api/control/agents/{agent_id}\" status=500 stage=read_after_submit domain=storage reason_code=runtime_db_error retryable=false commit_state=committed agent_id=reborn-cli identity_incarnation=1 raw_sql=\"SELECT * FROM secret\" path=/secret/server.db"
            .into(),
    );
    live_capture.push_line(
        "2027-01-02T08:10:01Z WARN holon_runtime::deletion: deletion phase failed agent_id=other-bg phase=Workspace error=SELECT * FROM /secret/bg.db"
            .into(),
    );
    live_capture.push_line(
        "2027-01-02T08:10:02Z ERROR holon::http: HTTP 5xx response request_id=req_unrelated_999 method=DELETE route=\"/api/control/agents/{agent_id}\" status=500 stage=unknown domain=unknown reason_code=unclassified_server_error retryable=false commit_state=unknown agent_id=other-agent"
            .into(),
    );

    // 1. Failing `submit`: exits non-zero, marks `attempt=submit`, missing SQLite code, not_accepted,
    //    and `format_attributed_delete_failure` directly correlates CLI `request_id` against `live_capture`.
    let out_submit_fail = isolated_holon_command(&home)
        .env("HOLON_HTTP_ADDR", &addr)
        .args(["agent", "delete", "reborn-cli", "-y", "--json"])
        .output()
        .expect("run submit failure");
    assert_eq!(out_submit_fail.status.code(), Some(1));
    assert!(out_submit_fail.stdout.is_empty());
    let stderr_submit = String::from_utf8_lossy(&out_submit_fail.stderr);
    let report_submit = format_attributed_delete_failure(
        "submit",
        out_submit_fail.status.code(),
        &stderr_submit,
        Some(&live_capture),
    );
    assert!(report_submit.contains("attempt=submit"), "{report_submit}");
    assert!(
        report_submit.contains("request_id=req_submit_target_01"),
        "{report_submit}"
    );
    assert!(
        report_submit.contains(
            "server_5xx_evidence: agent_id=reborn-cli commit_state=definitely_not_committed domain=storage identity_incarnation=1 method=DELETE reason_code=runtime_db_error request_id=req_submit_target_01 retryable=false route=/api/control/agents/{agent_id} stage=job_transaction status=500"
        ),
        "{report_submit}"
    );
    assert!(
        !report_submit.contains("req_unrelated_999"),
        "{report_submit}"
    );
    assert!(
        report_submit.contains("deletion_stage=job_transaction"),
        "{report_submit}"
    );
    assert!(
        report_submit.contains("deletion_accepted=not_accepted"),
        "{report_submit}"
    );
    assert!(
        report_submit.contains("persistence_certainty=definitely_not_committed"),
        "{report_submit}"
    );
    assert!(
        report_submit.contains("sqlite_code_status=missing"),
        "{report_submit}"
    );
    assert!(
        report_submit.contains("error_category=deletion_execution_unsettled"),
        "{report_submit}"
    );
    assert!(
        report_submit.contains("missing_evidence=no_matching_terminal_evidence"),
        "{report_submit}"
    );

    // 2. Successful `submit`: unchanged JSON stdout and empty stderr.
    let ok_json = run_json_with_env(
        &home,
        &["agent", "delete", "reborn-cli", "-y", "--json"],
        &envs,
    );
    assert_eq!(ok_json["job"]["status"], json!("pending"));
    assert_eq!(ok_json["job"]["deletion_id"], json!("del_cli_attr_1"));

    // 3. Failing `poll[1]`: exits non-zero, marks `attempt=poll[1]`, correlates ONLY `req_poll_target_02`
    //    via `format_attributed_delete_failure` (ignoring `req_unrelated_999` and background coordinator WARN),
    //    records `deletion_accepted=accepted` separately from `persistence_certainty=unknown`, preserves SQLite code 1.
    let out_poll_fail = isolated_holon_command(&home)
        .env("HOLON_HTTP_ADDR", &addr)
        .args(["agent", "delete", "reborn-cli", "-y", "--json"])
        .output()
        .expect("run poll[1] failure");
    assert_eq!(out_poll_fail.status.code(), Some(1));
    assert!(out_poll_fail.stdout.is_empty());
    let stderr_poll = String::from_utf8_lossy(&out_poll_fail.stderr);
    let report_poll = format_attributed_delete_failure(
        "poll[1]",
        out_poll_fail.status.code(),
        &stderr_poll,
        Some(&live_capture),
    );
    assert!(report_poll.contains("attempt=poll[1]"), "{report_poll}");
    assert!(
        report_poll.contains(
            "server_5xx_evidence: agent_id=reborn-cli commit_state=committed domain=storage identity_incarnation=1 method=DELETE reason_code=runtime_db_error request_id=req_poll_target_02 retryable=false route=/api/control/agents/{agent_id} stage=read_after_submit status=500"
        ),
        "{report_poll}"
    );
    assert!(
        report_poll.contains("operation=deletion_response.resource_counts"),
        "{report_poll}"
    );
    assert!(
        report_poll.contains("deletion_stage=read_after_submit"),
        "{report_poll}"
    );
    assert!(
        report_poll.contains("deletion_accepted=accepted"),
        "{report_poll}"
    );
    assert!(
        report_poll.contains("persistence_certainty=unknown"),
        "{report_poll}"
    );
    assert!(report_poll.contains("sqlite_code=1"), "{report_poll}");
    assert!(
        report_poll.contains("sqlite_extended_code=1"),
        "{report_poll}"
    );
    assert!(!report_poll.contains("req_unrelated_999"), "{report_poll}");

    // 4. Failing `poll[2]` `/detail` preflight after successful `submit`, with the matching
    //    server 5xx line pushed as the final line right before `mark_closed()`:
    //    - Preflight failure defaults `deletion_accepted=unknown` (since prior `submit` already accepted).
    //    - Poisoned server `code` is redacted from CLI stderr.
    //    - Atomic single-lock `LiveStderrCapture` still correlates `req_detail_fail_04` after `mark_closed()`.
    let out_preflight_fail = isolated_holon_command(&home)
        .env("HOLON_HTTP_ADDR", &addr)
        .args(["agent", "delete", "reborn-cli", "-y", "--json"])
        .output()
        .expect("run poll[2] preflight failure");
    assert_eq!(out_preflight_fail.status.code(), Some(1));
    assert!(out_preflight_fail.stdout.is_empty());
    let stderr_preflight = String::from_utf8_lossy(&out_preflight_fail.stderr);
    live_capture.push_line(
        "2027-01-02T08:10:03Z ERROR holon::http: HTTP 5xx response request_id=req_detail_fail_04 method=GET route=\"/api/control/agents/{agent_id}/detail\" status=500 stage=handler domain=storage reason_code=runtime_db_error retryable=false commit_state=unknown agent_id=reborn-cli"
            .into(),
    );
    live_capture.mark_closed();

    let report_preflight = format_attributed_delete_failure(
        "poll[2]",
        out_preflight_fail.status.code(),
        &stderr_preflight,
        Some(&live_capture),
    );
    assert!(
        report_preflight.contains("attempt=poll[2]"),
        "{report_preflight}"
    );
    assert!(
        report_preflight.contains("operation=agent_deletion.route_detail_preflight"),
        "{report_preflight}"
    );
    assert!(
        report_preflight.contains("deletion_stage=identity_admission"),
        "{report_preflight}"
    );
    assert!(
        report_preflight.contains("deletion_accepted=unknown"),
        "{report_preflight}"
    );
    assert!(
        report_preflight.contains("code=unknown"),
        "{report_preflight}"
    );
    assert!(
        report_preflight.contains(
            "server_5xx_evidence: agent_id=reborn-cli commit_state=unknown domain=storage method=GET reason_code=runtime_db_error request_id=req_detail_fail_04 retryable=false route=/api/control/agents/{agent_id}/detail stage=handler status=500"
        ),
        "{report_preflight}"
    );
    assert!(
        !report_preflight.contains("req_unrelated_999"),
        "{report_preflight}"
    );

    for surface in [
        &stderr_submit[..],
        &stderr_poll[..],
        &stderr_preflight[..],
        &report_submit,
        &report_poll,
        &report_preflight,
    ] {
        for forbidden in [
            "SELECT",
            "/secret",
            "Bearer",
            "sk-submit-99",
            "sk-poll-99",
            "sk-pre-99",
            "sk-code-99",
            "other-bg",
        ] {
            assert!(
                !surface.contains(forbidden),
                "diagnostic surface leaked {forbidden:?}: {surface}"
            );
        }
    }

    server_thread.join().expect("mock HTTP server thread");
}
