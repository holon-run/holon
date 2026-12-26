//! Compiled-daemon listen-first startup regressions for #4713.
//!
//! These tests spawn the real `holon serve` binary and prove, at process
//! level, that:
//! - the TCP listener binds before startup recovery finishes, so `/health`
//!   and the control status endpoint answer within seconds with a structured
//!   Starting/Reconciling phase instead of refusing connections;
//! - only agents holding in-flight obligations are recovered at startup, so a
//!   large set of dormant historical agents stays cold.
//!
//! Each invocation uses its own home, socket, environment, process group, and
//! mock provider port. No real provider or network endpoint is used.

#![cfg(unix)]

use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

const TOKEN: &str = "listen-first-test-secret-not-an-operator-token";
const AGENT_ID: &str = "main";
const DEADLINE: Duration = Duration::from_secs(180);
/// The listen-first contract: a bound listener must answer `/health` within
/// seconds of process start, even while startup recovery is still running.
const STARTUP_PROBE_BUDGET: Duration = Duration::from_secs(30);
const PROBE_JSON_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounded wall-clock budget for retrying the read-only status probe when a
/// child observer publication is transiently busy after readiness.
#[cfg(target_os = "linux")]
const TRANSIENT_STATUS_BUSY_DEADLINE: Duration = Duration::from_secs(30);
#[cfg(target_os = "linux")]
const TRANSIENT_STATUS_BUSY_BACKOFF: Duration = Duration::from_millis(100);
const RUNTIME_STATUS_PROBE_PATH: &str = "/api/control/runtime/status";

fn holon_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_holon")
        .map(PathBuf::from)
        .or_else(|| option_env!("CARGO_BIN_EXE_holon").map(PathBuf::from))
        .expect("Cargo must provide the compiled holon binary")
}

fn server_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn free_address() -> String {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string()
}

/// A mock OpenAI-compatible provider that can delay responses.
///
/// `delay` makes every model request sleep before answering, which is how this
/// suite injects a slow agent bootstrap: recovery calls bootstrap, bootstrap
/// asks the provider for a model turn, and that turn is slow on purpose.
struct MockProvider {
    address: String,
    hits: Arc<AtomicUsize>,
}

impl MockProvider {
    fn start(delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock provider listener");
        let address = listener.local_addr().unwrap().to_string();
        let delay = Arc::new(Mutex::new(delay));
        let hits = Arc::new(AtomicUsize::new(0));
        let thread_delay = delay.clone();
        let thread_hits = hits.clone();
        thread::spawn(move || {
            for connection in listener.incoming() {
                let Ok(mut stream) = connection else { continue };
                let delay = thread_delay.clone();
                let hits = thread_hits.clone();
                thread::spawn(move || handle_mock_connection(&mut stream, &delay, &hits));
            }
        });
        Self { address, hits }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<(String, Value)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&buffer).to_string();
        if let Some((head, rest)) = text.split_once("\r\n\r\n") {
            let path = head.lines().next()?.split_whitespace().nth(1)?.to_string();
            let content_length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if rest.len() >= content_length {
                let body: Value = serde_json::from_str(&rest[..content_length]).ok()?;
                return Some((path, body));
            }
        }
    }
}

fn write_mock_response(stream: &mut TcpStream, status: u16, reason: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn openai_text_body(text: &str) -> String {
    json!({
        "id": "resp_listen_first",
        "object": "response",
        "created_at": 0,
        "status": "completed",
        "model": "gpt-5.4",
        "output": [{
            "type": "message",
            "id": "msg_listen_first",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": text, "annotations": []}]
        }],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    })
    .to_string()
}

fn handle_mock_connection(stream: &mut TcpStream, delay: &Mutex<Duration>, hits: &AtomicUsize) {
    let Some((path, _request)) = read_http_request(stream) else {
        return;
    };
    // Model discovery and model turns are the slow path the tests inject.
    if !path.contains("models") && !path.ends_with("/responses") {
        write_mock_response(stream, 404, "Not Found", "{\"error\":\"not found\"}");
        return;
    }
    hits.fetch_add(1, Ordering::SeqCst);
    let delay = *delay.lock().unwrap();
    if !delay.is_zero() {
        thread::sleep(delay);
    }
    if path.ends_with("/responses") {
        write_mock_response(stream, 200, "OK", &openai_text_body("listen-first-ok"));
    } else {
        write_mock_response(
            stream,
            200,
            "OK",
            &json!({
                "object": "list",
                "data": [{"id": "gpt-5.4", "object": "model", "created": 0, "owned_by": "mock"}]
            })
            .to_string(),
        );
    }
}

struct Fixture {
    home: tempfile::TempDir,
    client: reqwest::blocking::Client,
    provider_env: Vec<(String, String)>,
    child: Option<Child>,
    stdout: PathBuf,
    stderr: PathBuf,
    address: String,
}

impl Fixture {
    fn new(provider: &MockProvider) -> Self {
        let home = tempfile::tempdir().expect("isolated HOLON_HOME");
        fs::create_dir_all(home.path().join("ui")).unwrap();
        fs::write(home.path().join("ui/index.html"), "listen-first-ui").unwrap();
        fs::write(home.path().join("control.token"), TOKEN).unwrap();
        let client = reqwest::blocking::Client::builder()
            .timeout(PROBE_JSON_TIMEOUT)
            .build()
            .expect("blocking HTTP client");
        Self {
            home,
            client,
            provider_env: vec![
                ("HOLON_MODEL".to_string(), "openai/gpt-5.4".to_string()),
                (
                    "OPENAI_API_KEY".to_string(),
                    "listen-first-test-key".to_string(),
                ),
                (
                    "OPENAI_BASE_URL".to_string(),
                    format!("http://{}", provider.address),
                ),
            ],
            child: None,
            stdout: PathBuf::new(),
            stderr: PathBuf::new(),
            address: String::new(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    /// Spawn `holon serve` and return at process start, without waiting for
    /// readiness: the whole point of this suite is to observe the pre-ready
    /// window.
    fn spawn_serve(&mut self) {
        self.spawn_serve_as(AGENT_ID);
    }

    fn spawn_serve_as(&mut self, agent_id: &str) {
        let address = free_address();
        self.stdout = self.path("serve.stdout");
        self.stderr = self.path("serve.stderr");
        let mut command = Command::new(holon_bin());
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_WORKSPACE_DIR", self.home.path())
            .env("HOLON_SOCKET_PATH", self.path("run/control.sock"))
            .env("HOLON_AGENT_ID", agent_id)
            .env("HOLON_DAEMON_START_TIMEOUT_SECS", "60")
            .env("RUST_LOG", "info")
            .envs(self.provider_env.iter().cloned())
            .current_dir(self.home.path())
            .stdin(Stdio::null())
            .process_group(0)
            .args([
                "serve",
                "--listen",
                &address,
                "--token-file",
                "control.token",
                "--web-dist",
                "ui",
                "--desktop-integration=false",
            ])
            .stdout(Stdio::from(File::create(&self.stdout).unwrap()))
            .stderr(Stdio::from(File::create(&self.stderr).unwrap()));
        self.child = Some(command.spawn().expect("spawn isolated holon serve"));
        self.address = address;
    }

    fn diagnostics(&self) -> String {
        let stdout = fs::read_to_string(&self.stdout).unwrap_or_default();
        let stderr = fs::read_to_string(&self.stderr).unwrap_or_default();
        format!("--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}")
    }

    fn assert_alive(&mut self) {
        if let Some(child) = self.child.as_mut() {
            assert!(
                child.try_wait().expect("poll serve").is_none(),
                "serve exited unexpectedly:\n{}",
                self.diagnostics()
            );
        }
    }

    fn probe_json(&self, path: &str, bearer: bool) -> Result<(u16, Value), String> {
        self.probe_json_with_timeout(path, bearer, PROBE_JSON_TIMEOUT)
    }

    fn probe_json_with_timeout(
        &self,
        path: &str,
        bearer: bool,
        timeout: Duration,
    ) -> Result<(u16, Value), String> {
        let mut request = self
            .client
            .get(format!("http://{}{path}", self.address))
            .timeout(timeout);
        if bearer {
            request = request.bearer_auth(TOKEN);
        }
        let response = request.send().map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let value = response.json().unwrap_or(Value::Null);
        Ok((status, value))
    }

    /// Probe a control path over the unix socket with raw HTTP/1.1.
    ///
    /// The unix control surface is trusted local admission: readiness and
    /// status probes carry no bearer token, so during the listen-first
    /// startup window they must observe the same structured Starting state
    /// `daemon status` reports instead of a 401 (#4713).
    fn probe_json_unix(&self, path: &str) -> Result<(u16, Value), String> {
        use std::os::unix::net::UnixStream;
        let mut stream =
            UnixStream::connect(self.path("run/control.sock")).map_err(|e| e.to_string())?;
        let request = format!("GET {path} HTTP/1.1\r\nHost: holon\r\nConnection: close\r\n\r\n");
        stream
            .write_all(request.as_bytes())
            .map_err(|error| error.to_string())?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|error| error.to_string())?;
        let text = String::from_utf8_lossy(&raw);
        let status = text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .unwrap_or_default();
        let value = serde_json::from_str(body).unwrap_or(Value::Null);
        Ok((status, value))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = libc_kill(child);
        }
    }
}

/// Match only the exact retryable transient publication-busy signature used
/// by the status routes; every other response must stay visible to callers.
fn is_transient_publication_busy(status_code: u16, body: &Value) -> bool {
    status_code == 503
        && body["code"] == "runtime_db_busy"
        && body["retryable"] == true
        && body["context"]["persistence_certainty"] == "definitely_not_committed"
        && matches!(
            body["context"]["operation"].as_str(),
            Some("observer publication" | "child observer publication")
        )
}

/// Probe a status path with a bounded wall-clock retry for transient observer
/// publication busy.
///
/// Each attempt receives the remaining wall-clock budget, so the caller can
/// cap its request timeout and a slow response cannot extend the budget. No
/// new attempt starts once the deadline has passed. Non-retryable responses
/// are returned unchanged, while an exhausted budget returns the last
/// transient-busy status code and response body in the error instead of
/// collapsing to a bare assertion failure.
fn probe_json_retrying_transient_busy<F>(
    path: &str,
    budget: Duration,
    backoff: Duration,
    mut probe: F,
) -> Result<(u16, Value), String>
where
    F: FnMut(Duration) -> Result<(u16, Value), String>,
{
    let started = Instant::now();
    let deadline = started + budget;
    let mut attempts = 0usize;
    let mut last_busy: Option<(u16, Value)> = None;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(match last_busy {
                Some((status_code, body)) => transient_busy_exhausted_error(
                    path,
                    status_code,
                    &body,
                    attempts,
                    now.duration_since(started),
                    budget,
                    None,
                ),
                None => format!("{path}: probe budget {budget:?} exhausted before any attempt"),
            });
        }
        let result = probe(remaining);
        let now = Instant::now();
        let (status_code, body) = match result {
            Ok(response) => response,
            Err(error) => {
                return Err(match last_busy {
                    Some((status_code, body)) if now >= deadline => transient_busy_exhausted_error(
                        path,
                        status_code,
                        &body,
                        attempts,
                        now.duration_since(started),
                        budget,
                        Some(&error),
                    ),
                    Some((status_code, body)) => format!(
                        "{path}: HTTP {status_code} transient publication busy after \
                         {attempts} attempt(s), then retry probe failed: {error}; \
                         last response: {body}"
                    ),
                    None => error,
                });
            }
        };
        attempts += 1;
        if !is_transient_publication_busy(status_code, &body) {
            return Ok((status_code, body));
        }
        last_busy = Some((status_code, body));
        if now >= deadline {
            let (status_code, body) = last_busy.as_ref().expect("just recorded");
            return Err(transient_busy_exhausted_error(
                path,
                *status_code,
                body,
                attempts,
                now.duration_since(started),
                budget,
                None,
            ));
        }
        let (status_code, body) = last_busy.as_ref().expect("just recorded");
        let sleep_for = backoff.min(deadline.saturating_duration_since(now));
        eprintln!(
            "{path}: transient publication busy on attempt {attempts} (HTTP {status_code}, \
             operation={}); retrying after {}ms",
            body["context"]["operation"].as_str().unwrap_or("<missing>"),
            sleep_for.as_millis(),
        );
        thread::sleep(sleep_for);
    }
}

fn transient_busy_exhausted_error(
    path: &str,
    status_code: u16,
    body: &Value,
    attempts: usize,
    waited: Duration,
    budget: Duration,
    probe_error: Option<&str>,
) -> String {
    let probe_suffix = probe_error
        .map(|error| format!(" (last retry probe error: {error})"))
        .unwrap_or_default();
    format!(
        "{path}: HTTP {status_code} transient publication busy persisted after \
         {attempts} attempt(s) and {waited:?} (budget {budget:?}): {body}{probe_suffix}"
    )
}

// Minimal process-group kill without an extra dependency: SIGKILL the child.
fn libc_kill(child: &mut Child) -> std::io::Result<()> {
    use std::process::Command as StdCommand;
    let _ = StdCommand::new("kill")
        .arg("-9")
        .arg(child.id().to_string())
        .status();
    let _ = child.wait();
    Ok(())
}

/// Probe `/health` and `/api/control/runtime/status` until the listener
/// answers, then assert the structured starting phase was observable.
///
/// `/health` needs no token: it must answer as soon as the listener binds,
/// even while startup recovery is still running.
fn wait_for_starting_health(fixture: &mut Fixture) -> Value {
    let deadline = Instant::now() + STARTUP_PROBE_BUDGET;
    let mut last_error = String::from("no probe attempt");
    let mut observed_starting: Option<Value> = None;
    loop {
        fixture.assert_alive();
        match fixture.probe_json("/health", false) {
            Ok((status, body)) => {
                assert_eq!(
                    status,
                    200,
                    "/health must answer 200 once bound: {body}\n{}",
                    fixture.diagnostics()
                );
                if body["healthy"] == false
                    && body["startup"]["phase"]
                        .as_str()
                        .is_some_and(|phase| phase != "ready")
                {
                    observed_starting = Some(body);
                }
                if let Some(observed) = observed_starting {
                    return observed;
                }
                // The daemon may have finished startup before the first
                // probe on a fast machine; keep polling for either shape.
            }
            Err(error) => last_error = error,
        }
        if Instant::now() >= deadline {
            panic!(
                "listen-first /health never reported a starting phase within {:?} (last error: {last_error})\n{}",
                STARTUP_PROBE_BUDGET,
                fixture.diagnostics()
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn create_agent(fixture: &Fixture, agent_id: &str) {
    let response = fixture
        .client
        .post(format!(
            "http://{}/api/control/agents/{agent_id}/create",
            fixture.address
        ))
        .bearer_auth(TOKEN)
        .json(&json!({}))
        .send()
        .expect("create agent");
    assert!(
        response.status().is_success(),
        "agent {agent_id} creation rejected: {:?}",
        response.text()
    );
}

fn create_active_timer(fixture: &Fixture, agent_id: &str) {
    let response = fixture
        .client
        .post(format!(
            "http://{}/api/control/agents/{agent_id}/timers",
            fixture.address
        ))
        .bearer_auth(TOKEN)
        .json(&json!({
            "instruction": "listen-first obligated timer",
            "duration_ms": 3_600_000
        }))
        .send()
        .expect("create timer");
    assert!(
        response.status().is_success(),
        "timer creation for {agent_id} rejected: {:?}",
        response.text()
    );
}

fn wait_readiness(fixture: &mut Fixture, provider: &MockProvider) {
    let _ = wait_healthy_ready(fixture, provider);
}

/// Wait until `/health` reports HTTP 200 with both `healthy == true` and
/// `startup.phase == "ready"`. A 200 response while `reconciling` or
/// `healthy == false` is explicitly not ready.
fn wait_healthy_ready(fixture: &mut Fixture, provider: &MockProvider) -> Value {
    let deadline = Instant::now() + DEADLINE;
    loop {
        fixture.assert_alive();
        if let Ok((200, body)) = fixture.probe_json("/health", false) {
            if body["healthy"] == true && body["startup"]["phase"] == "ready" {
                return body;
            }
        }
        if Instant::now() >= deadline {
            panic!(
                "daemon never reached healthy+ready ({:?} provider hits)\n{}",
                provider.hits(),
                fixture.diagnostics()
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn legacy_tombstone_allows_daemon_startup_without_rebinding_history() {
    use rusqlite::{Connection, OpenFlags};

    const LEGACY_AGENT: &str = "golden-agent-v123";
    const HISTORY_MESSAGE: &str = "golden-history-v123";
    let _guard = server_lock();
    let provider = MockProvider::start(Duration::ZERO);
    for tombstoned in [true, false] {
        let mut fixture = Fixture::new(&provider);
        let path = fixture.path("state/runtime.sqlite");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/golden_db/v125_pre_canonical_scheduling.sqlite"
            ),
            &path,
        )
        .unwrap();
        let original_body: String = {
            let db = Connection::open(&path).unwrap();
            let scalar = |sql| db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
            assert_eq!(scalar("SELECT MAX(version) FROM schema_migrations"), 125);
            assert_eq!(
                scalar("SELECT COUNT(*) FROM queue_entries WHERE message_id='golden-history-v123'"),
                0
            );
            // The completed golden Turn selects this Message via its trigger and
            // input_message_ids. Keep its physical body in both copies.
            let mutation = if tombstoned {
                "UPDATE input_evidence_current SET availability='pruned'"
            } else {
                "DELETE FROM input_evidence_current"
            };
            assert_eq!(
                db.execute(
                    &format!(
                        "{mutation} WHERE agent_id=?1 AND identity_incarnation=1
                         AND family='message' AND record_id=?2
                         AND revision=2 AND availability='present'"
                    ),
                    [LEGACY_AGENT, HISTORY_MESSAGE],
                )
                .unwrap(),
                1
            );
            db.query_row(
                "SELECT payload_json FROM messages WHERE agent_id=?1 AND message_id=?2",
                [LEGACY_AGENT, HISTORY_MESSAGE],
                |row| row.get(0),
            )
            .unwrap()
        };
        fixture.spawn_serve_as(LEGACY_AGENT);
        if tombstoned {
            wait_readiness(&mut fixture, &provider);
            let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let retained: (String, Option<i64>, Option<i64>, i64) = db
                .query_row(
                    "SELECT m.payload_json,m.identity_incarnation,m.input_evidence_revision,
                            p.prune_revision
                     FROM messages m JOIN input_evidence_prune_tombstones p
                       ON p.agent_id=m.agent_id AND p.record_id=m.message_id
                     WHERE m.agent_id=?1 AND m.message_id=?2
                       AND p.identity_incarnation=1 AND p.family='message'",
                    [LEGACY_AGENT, HISTORY_MESSAGE],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .unwrap();
            assert_eq!(retained, (original_body, None, None, 2));
            let repaired: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=132)",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(repaired);
        } else {
            // A successful start would not demonstrate that the historical
            // Message was selected by startup evidence preparation.
            let deadline = Instant::now() + DEADLINE;
            loop {
                if let Some(status) = fixture.child.as_mut().unwrap().try_wait().unwrap() {
                    fixture.child = None;
                    let diagnostics = fixture.diagnostics();
                    assert!(
                        !status.success()
                            && diagnostics.contains(
                                "input evidence needs qualified preparation: golden-history-v123"
                            ),
                        "expected startup preparation to fail on {HISTORY_MESSAGE}:\n{diagnostics}"
                    );
                    break;
                }
                assert!(
                    !matches!(fixture.probe_json("/health", false), Ok((200, body))
                        if body["startup"]["phase"] == "ready"),
                    "missing tombstone did not prevent readiness:\n{}",
                    fixture.diagnostics()
                );
                assert!(
                    Instant::now() < deadline,
                    "no startup preparation failure:\n{}",
                    fixture.diagnostics()
                );
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[test]
fn listen_first_health_answers_during_slow_startup_recovery() {
    let _lock = server_lock();
    // A deliberately slow provider makes obligated-agent bootstrap slow, so
    // the recovery window stays open long enough to observe from outside.
    let provider = MockProvider::start(Duration::from_millis(1_500));
    let mut fixture = Fixture::new(&provider);

    // First boot: create the obligated agent (active timer = in-flight
    // obligation) plus dormant historical agents that must stay cold.
    fixture.spawn_serve();
    wait_readiness(&mut fixture, &provider);
    create_agent(&fixture, AGENT_ID);
    create_active_timer(&fixture, AGENT_ID);
    for idx in 0..10 {
        let dormant = format!("dormant-{idx}");
        create_agent(&fixture, &dormant);
    }
    // Stop the first daemon; second boot is the listen-first scenario.
    fixture.child.as_mut().unwrap().kill().ok();
    fixture.child.take().unwrap().wait().ok();
    let dormant_hits_before = provider.hits();

    fixture.spawn_serve();
    let starting = wait_for_starting_health(&mut fixture);
    // Business routes only exist after the router swap. During the startup
    // window they must answer 503 (retryable), not 404, so clients can tell
    // a starting daemon from a stopped one.
    let (unavailable_status, unavailable_body) = fixture
        .probe_json("/api/agents/main/status", true)
        .expect("probe a business route during the startup window");
    assert_eq!(
        unavailable_status, 503,
        "business routes must answer 503 while starting, body: {unavailable_body}"
    );
    // Contract: a structured Starting phase name, elapsed time, and counters.
    let phase = starting["startup"]["phase"].as_str().unwrap_or_default();
    assert!(
        ["starting", "reconciling", "preparing_default_agent"].contains(&phase),
        "unexpected starting phase {phase:?}: {starting}"
    );
    assert!(
        starting["startup"]["elapsed_ms"].is_u64(),
        "starting window must report elapsed time: {starting}"
    );
    assert!(
        starting["startup"]["progress"].is_object(),
        "starting window must report progress counters: {starting}"
    );
    // The default agent (main) is obligated through its timer; the dormant
    // shard must not be bootstrapped by the second boot.
    wait_readiness(&mut fixture, &provider);
    let dormant_hits_after = provider.hits();
    let dormant_extra = dormant_hits_after.saturating_sub(dormant_hits_before);
    assert!(
        dormant_extra <= 4,
        "dormant agents must stay cold across restart; provider saw {dormant_extra} extra model calls\n{}",
        fixture.diagnostics()
    );
}

#[test]
fn listen_first_status_reports_startup_field_while_recovering() {
    let _lock = server_lock();
    let provider = MockProvider::start(Duration::from_millis(1_500));
    let mut fixture = Fixture::new(&provider);
    fixture.spawn_serve();
    wait_readiness(&mut fixture, &provider);
    create_agent(&fixture, AGENT_ID);
    create_active_timer(&fixture, AGENT_ID);
    fixture.child.as_mut().unwrap().kill().ok();
    fixture.child.take().unwrap().wait().ok();

    fixture.spawn_serve();
    let starting = wait_for_starting_health(&mut fixture);
    // The unix control socket serves the pre-recovery probe router with the
    // unix transport flavor: `daemon status` probes readiness over it without
    // a bearer token, so it must answer the structured Starting state there
    // instead of rejecting the probe with a 401 (#4713).
    let unix_deadline = Instant::now() + STARTUP_PROBE_BUDGET;
    loop {
        fixture.assert_alive();
        match fixture.probe_json_unix("/api/control/runtime/readiness") {
            Ok((200, body)) => {
                assert_eq!(body["ok"], true, "unix readiness body: {body}");
                assert!(
                    body["startup"]["phase"]
                        .as_str()
                        .is_some_and(|phase| phase != "ready"),
                    "unix readiness must report the starting phase: {body}"
                );
                break;
            }
            Ok((status, body)) => panic!(
                "unix readiness probe must answer 200 while starting, got {status}: {body}\n{}",
                fixture.diagnostics()
            ),
            Err(error) => {
                // The unix socket binds right after the primary listener; keep
                // polling until the control surface accepts the probe.
                if Instant::now() >= unix_deadline {
                    panic!(
                        "unix readiness probe never answered within {:?} (last error: {error})\n{}",
                        STARTUP_PROBE_BUDGET,
                        fixture.diagnostics()
                    );
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    // `/health` answered the pre-recovery probe router with a structured
    // starting phase. The full control status endpoint only becomes reachable
    // after the router swap, so it must report the same structured startup
    // block in its terminal `ready` phase - never a missing field.
    let observed_phase = starting["startup"]["phase"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let deadline = Instant::now() + STARTUP_PROBE_BUDGET;
    loop {
        fixture.assert_alive();
        if let Ok((200, body)) = fixture.probe_json("/api/control/runtime/status", true) {
            if let Some(startup) = body.get("startup") {
                assert!(startup["phase_elapsed_ms"].is_u64(), "{body}");
                let phase = startup["phase"].as_str().unwrap_or_default();
                if phase == "ready" {
                    assert_eq!(body["healthy"], true, "ready must be healthy: {body}");
                } else {
                    assert_eq!(
                        body["healthy"], false,
                        "a starting phase must not report healthy: {body}"
                    );
                }
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "runtime status never carried a startup block\n{}",
            fixture.diagnostics()
        );
        thread::sleep(Duration::from_millis(100));
    }
    // `/health` observed a real starting phase, not ready.
    assert_ne!(observed_phase, "ready", "/health must observe startup");
}

fn delete_agent_and_wait_completed(fixture: &mut Fixture, agent_id: &str) {
    let response = fixture
        .client
        .delete(format!(
            "http://{}/api/control/agents/{agent_id}",
            fixture.address
        ))
        .bearer_auth(TOKEN)
        .json(&json!({}))
        .send()
        .expect("delete agent");
    assert!(
        response.status().is_success(),
        "agent {agent_id} deletion rejected: {:?}",
        response.text()
    );
    let deadline = Instant::now() + STARTUP_PROBE_BUDGET;
    loop {
        fixture.assert_alive();
        if let Ok((200, body)) = fixture.probe_json(
            &format!("/api/control/agents/{agent_id}/delete-status"),
            true,
        ) {
            if body["job"]["status"] == "completed" && body["job"]["phase"] == "finalize" {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "agent {agent_id} deletion never completed\n{}",
            fixture.diagnostics()
        );
        thread::sleep(Duration::from_millis(100));
    }
}

fn stop_serve_gracefully(fixture: &mut Fixture) {
    if let Some(mut child) = fixture.child.take() {
        let _ = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .status();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if child.try_wait().expect("poll serve stop").is_some() {
                return;
            }
            if Instant::now() >= deadline {
                let _ = libc_kill(&mut child);
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let file_type = entry.file_type().unwrap();
        let name = entry.file_name();
        // Skip runtime sockets/pid/logs when restoring unconsumed state.
        if name == "run" || name == "serve.stdout" || name == "serve.stderr" {
            continue;
        }
        let target = dst.join(&name);
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn listen_first_small_fixture_reconciles_independently_and_second_boot_is_idempotent() {
    use rusqlite::{Connection, OpenFlags};

    let _lock = server_lock();
    let provider = MockProvider::start(Duration::ZERO);
    let mut template = Fixture::new(&provider);
    template.spawn_serve();
    wait_healthy_ready(&mut template, &provider);

    // Fixed active obligated agents (default main + 2 named active agents).
    create_agent(&template, AGENT_ID);
    create_active_timer(&template, AGENT_ID);
    for active in ["active-01", "active-02"] {
        create_agent(&template, active);
        create_active_timer(&template, active);
    }
    // Legally completed deleted historical identities.
    for deleted in ["deleted-01", "deleted-02"] {
        create_agent(&template, deleted);
        delete_agent_and_wait_completed(&mut template, deleted);
    }
    stop_serve_gracefully(&mut template);

    // Independently restore the unconsumed template into a fresh isolated home.
    let mut run = Fixture::new(&provider);
    copy_dir_recursive(template.home.path(), run.home.path());

    // First boot on restored copy.
    run.spawn_serve();
    let ready_body = wait_healthy_ready(&mut run, &provider);
    assert_eq!(ready_body["healthy"], true, "{ready_body}");
    assert_eq!(ready_body["startup"]["phase"], "ready", "{ready_body}");
    let first_logs = run.diagnostics();
    for marker in [
        "storage_prepare",
        "storage_prepare.db_open_lock",
        "storage_prepare.schema_migrate",
        "storage_prepare.legacy_dispatch_backfill",
        "storage_prepare.metadata_compat",
        "storage_prepare.observer_verify",
        "storage_prepare.protection_init",
        "host_init",
        "durable_reconcile",
        "startup_checkpoint_settlement",
        "startup_checkpoint_discovery",
        "startup_checkpoint_final_read",
        "startup durable reconciliation completed",
        "startup agent recovery summary",
    ] {
        assert!(
            first_logs.contains(marker),
            "first boot logs missing {marker:?}:\n{first_logs}"
        );
    }
    for forbidden in [
        "host_init.db_open_lock",
        "host_init.schema_migrate",
        "host_init.legacy_dispatch_backfill",
        "host_init.metadata_compat",
        "host_init.observer_verify",
        "host_init.protection_init",
    ] {
        assert!(
            !first_logs.contains(forbidden),
            "direct serve must reuse prepared RuntimeDb instead of running {forbidden:?}:\n{first_logs}"
        );
    }
    assert_eq!(
        first_logs
            .matches("runtime db reader pool limits initialized")
            .count(),
        1,
        "direct serve must initialize reader pools once:\n{first_logs}"
    );
    #[cfg(target_os = "linux")]
    {
        let (status_code, status_body) = probe_json_retrying_transient_busy(
            RUNTIME_STATUS_PROBE_PATH,
            TRANSIENT_STATUS_BUSY_DEADLINE,
            TRANSIENT_STATUS_BUSY_BACKOFF,
            |remaining| {
                run.probe_json_with_timeout(
                    RUNTIME_STATUS_PROBE_PATH,
                    true,
                    remaining.min(PROBE_JSON_TIMEOUT),
                )
            },
        )
        .expect("control runtime status");
        assert_eq!(status_code, 200, "{status_body}");
        assert_eq!(
            status_body["runtime_db_protection"]["state"], "protected",
            "Linux direct serve must stay protected after handoff: {status_body}"
        );
    }
    stop_serve_gracefully(&mut run);

    let db_path = run.path("state/runtime.sqlite");
    let query_counts = |path: &std::path::Path| -> (usize, usize, usize, usize, usize, usize) {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let q = |sql: &str| -> usize { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        (
            q("SELECT COUNT(*) FROM agent_identities WHERE status = 'active'"),
            q("SELECT COUNT(*) FROM agent_identities WHERE status = 'deleted'"),
            q("SELECT COUNT(*) FROM agent_identity_reservations WHERE reservation_state = 'retired'"),
            q("SELECT COUNT(*) FROM timers WHERE status = 'active'"),
            q("SELECT COUNT(*) FROM dispatch_memory_checkpoints WHERE state != 'done'"),
            q("SELECT COUNT(*) FROM audit_events WHERE kind = 'orphaned_queue_claim_recovered'"),
        )
    };
    let counts_after_first = query_counts(&db_path);
    assert_eq!(counts_after_first.0, 3, "active identities");
    assert_eq!(counts_after_first.1, 2, "deleted identities");
    assert_eq!(counts_after_first.2, 2, "retired reservations");
    assert_eq!(counts_after_first.3, 3, "active timers");
    assert_eq!(counts_after_first.4, 0, "unfinished checkpoints");

    // Second boot on the same settled home must be strictly idempotent.
    run.spawn_serve();
    let second_ready = wait_healthy_ready(&mut run, &provider);
    assert_eq!(second_ready["healthy"], true, "{second_ready}");
    assert_eq!(second_ready["startup"]["phase"], "ready", "{second_ready}");
    let second_logs = run.diagnostics();
    assert!(
        second_logs.contains("interrupted_turns=0")
            && second_logs.contains("queue_entries_changed=0")
            && second_logs.contains("invariant_violations=0"),
        "second boot must reconcile cleanly with zero mutations:\n{second_logs}"
    );
    stop_serve_gracefully(&mut run);

    let counts_after_second = query_counts(&db_path);
    assert_eq!(
        counts_after_second, counts_after_first,
        "second boot must preserve counts without duplicate recovery events"
    );
}

#[test]
fn direct_serve_reuses_prepared_db_and_preserves_cross_process_handoff_and_cli_boundaries() {
    use rusqlite::Connection;

    fn count_phase_finished_ok(logs: &str, phase: &str) -> usize {
        logs.lines()
            .filter(|line| {
                line.contains(&format!("phase=\"{phase}\""))
                    && line.contains("state=\"finished\"")
                    && line.contains("outcome=\"ok\"")
            })
            .count()
    }

    fn assert_direct_serve_single_open(logs: &str) {
        for phase in [
            "storage_prepare",
            "storage_prepare.db_open_lock",
            "storage_prepare.schema_migrate",
            "storage_prepare.legacy_dispatch_backfill",
            "storage_prepare.metadata_compat",
            "storage_prepare.observer_verify",
            "storage_prepare.protection_init",
            "host_init",
        ] {
            assert_eq!(
                count_phase_finished_ok(logs, phase),
                1,
                "expected {phase} ok once:\n{logs}"
            );
        }
        for phase in [
            "host_init.db_open_lock",
            "host_init.schema_migrate",
            "host_init.legacy_dispatch_backfill",
            "host_init.metadata_compat",
            "host_init.observer_verify",
            "host_init.protection_init",
        ] {
            assert_eq!(
                count_phase_finished_ok(logs, phase),
                0,
                "direct serve must not execute {phase}:\n{logs}"
            );
        }
        assert_eq!(
            logs.matches("runtime db reader pool limits initialized")
                .count(),
            1,
            "direct serve must initialize reader pools once:\n{logs}"
        );
    }

    let _lock = server_lock();
    let provider = MockProvider::start(Duration::ZERO);
    let mut fixture = Fixture::new(&provider);

    // 1. Fresh DB direct serve: single open, no backup, protected on Linux, excludes second serve & offline migrate,
    // while read-only CLI validate-startup still succeeds.
    fixture.spawn_serve();
    let ready = wait_healthy_ready(&mut fixture, &provider);
    assert_eq!(ready["healthy"], true, "{ready}");
    assert_eq!(ready["startup"]["phase"], "ready", "{ready}");
    #[cfg(target_os = "linux")]
    {
        let (status_code, status_body) = fixture
            .probe_json("/api/control/runtime/status", true)
            .expect("runtime status");
        assert_eq!(status_code, 200, "{status_body}");
        assert_eq!(
            status_body["runtime_db_protection"]["state"], "protected",
            "{status_body}"
        );
    }

    // Second `serve` and offline `--migrate` must be rejected while maintenance lease is held.
    let second_serve = Command::new(holon_bin())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", fixture.home.path())
        .env("HOLON_HOME", fixture.home.path())
        .env("HOLON_WORKSPACE_DIR", fixture.home.path())
        .env("HOLON_SOCKET_PATH", fixture.path("run/control.sock"))
        .envs(fixture.provider_env.iter().cloned())
        .current_dir(fixture.home.path())
        .args([
            "serve",
            "--listen",
            &free_address(),
            "--token-file",
            "control.token",
            "--desktop-integration=false",
        ])
        .output()
        .expect("spawn competing serve");
    assert!(
        !second_serve.status.success(),
        "second serve must be rejected while first serve holds the maintenance lease"
    );

    let offline_migrate = Command::new(holon_bin())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", fixture.home.path())
        .env("HOLON_HOME", fixture.home.path())
        .env("HOLON_WORKSPACE_DIR", fixture.home.path())
        .env("HOLON_SOCKET_PATH", fixture.path("run/control.sock"))
        .envs(fixture.provider_env.iter().cloned())
        .current_dir(fixture.home.path())
        .args(["daemon", "validate-startup", "--migrate"])
        .output()
        .expect("run competing offline migrate");
    assert!(
        !offline_migrate.status.success(),
        "offline maintenance must be rejected while serve holds the maintenance lease"
    );

    let readonly_validate = Command::new(holon_bin())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", fixture.home.path())
        .env("HOLON_HOME", fixture.home.path())
        .env("HOLON_WORKSPACE_DIR", fixture.home.path())
        .env("HOLON_SOCKET_PATH", fixture.path("run/control.sock"))
        .envs(fixture.provider_env.iter().cloned())
        .current_dir(fixture.home.path())
        .args(["daemon", "validate-startup", "--json"])
        .output()
        .expect("run read-only validate-startup");
    assert!(
        readonly_validate.status.success(),
        "ordinary read-only CLI validate-startup must keep working while serve runs: stderr={}",
        String::from_utf8_lossy(&readonly_validate.stderr)
    );

    stop_serve_gracefully(&mut fixture);
    let fresh_logs = fixture.diagnostics();
    assert_direct_serve_single_open(&fresh_logs);
    assert_eq!(
        fresh_logs.matches("runtime schema backup timings").count(),
        0
    );

    // 2. Current-schema direct serve: single open, 0 backups, 0 migrations.
    fixture.spawn_serve();
    wait_healthy_ready(&mut fixture, &provider);
    stop_serve_gracefully(&mut fixture);
    let current_logs = fixture.diagnostics();
    assert_direct_serve_single_open(&current_logs);
    assert_eq!(
        current_logs
            .matches("runtime schema backup timings")
            .count(),
        0
    );
    assert_eq!(
        current_logs
            .matches("finished runtime database migration")
            .count(),
        0
    );

    // 3a. Compatible cross-version upgrade (`HEAD - 1` -> `HEAD` when the
    // trailing migration is declared backward-compatible): single open, 0
    // backups, 1 migration.
    {
        let mut compat_fixture = Fixture::new(&provider);
        {
            fs::create_dir_all(compat_fixture.path("state")).unwrap();
            let mut conn = Connection::open(compat_fixture.path("state/runtime.sqlite")).unwrap();
            holon_runtime::runtime_db::migrations::create_previous_schema_fixture(&mut conn)
                .unwrap();
        }
        compat_fixture.spawn_serve();
        wait_healthy_ready(&mut compat_fixture, &provider);
        stop_serve_gracefully(&mut compat_fixture);
        let compat_upgrade_logs = compat_fixture.diagnostics();
        assert_direct_serve_single_open(&compat_upgrade_logs);
        assert_eq!(
            compat_upgrade_logs
                .matches("runtime schema backup timings")
                .count(),
            0,
            "backward-compatible upgrade must skip verified backup:\n{compat_upgrade_logs}"
        );
        assert_eq!(
            compat_upgrade_logs
                .matches("finished runtime database migration")
                .count(),
            1,
            "backward-compatible upgrade must run latest migration once:\n{compat_upgrade_logs}"
        );
    }

    // 3b. Backup-required cross-version upgrade (spanning an incompatible
    // migration): start with the actual prior schema requiring backup ->
    // exactly 1 verified backup + all pending migrations.
    let mut fixture = Fixture::new(&provider);
    let expected_migrations = {
        fs::create_dir_all(fixture.path("state")).unwrap();
        let mut conn = Connection::open(fixture.path("state/runtime.sqlite")).unwrap();
        let (_base_version, pending_migrations) =
            holon_runtime::runtime_db::migrations::create_backup_required_schema_fixture(&mut conn)
                .unwrap();
        pending_migrations
    };
    fixture.spawn_serve();
    wait_healthy_ready(&mut fixture, &provider);
    stop_serve_gracefully(&mut fixture);
    let upgrade_logs = fixture.diagnostics();
    assert_direct_serve_single_open(&upgrade_logs);
    assert_eq!(
        upgrade_logs
            .matches("runtime schema backup timings")
            .count(),
        1,
        "incompatible upgrade must verify one backup:\n{upgrade_logs}"
    );
    assert_eq!(
        upgrade_logs
            .matches("finished runtime database migration")
            .count(),
        expected_migrations,
        "incompatible upgrade must run all pending migrations once:\n{upgrade_logs}"
    );

    // 4. Cross-process handoff (`holon daemon start` -> child `holon serve`):
    // parent runs storage_prepare once; child runs host_init full DB open once.
    let daemon_addr = free_address();
    let parent = Command::new(holon_bin())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", fixture.home.path())
        .env("HOLON_HOME", fixture.home.path())
        .env("HOLON_WORKSPACE_DIR", fixture.home.path())
        .env("HOLON_SOCKET_PATH", fixture.path("run/control.sock"))
        .env("HOLON_CONTROL_TOKEN", TOKEN)
        .env("RUST_LOG", "info")
        .envs(fixture.provider_env.iter().cloned())
        .current_dir(fixture.home.path())
        .args([
            "daemon",
            "start",
            "--listen",
            &daemon_addr,
            "--desktop-integration=false",
        ])
        .output()
        .expect("run daemon start");
    assert!(
        parent.status.success(),
        "daemon start failed: stdout={} stderr={}",
        String::from_utf8_lossy(&parent.stdout),
        String::from_utf8_lossy(&parent.stderr)
    );
    let parent_stderr = String::from_utf8_lossy(&parent.stderr).to_string();
    let child_log = fs::read_to_string(fixture.path("run/daemon.log")).unwrap_or_default();
    let stop = Command::new(holon_bin())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", fixture.home.path())
        .env("HOLON_HOME", fixture.home.path())
        .env("HOLON_WORKSPACE_DIR", fixture.home.path())
        .env("HOLON_SOCKET_PATH", fixture.path("run/control.sock"))
        .envs(fixture.provider_env.iter().cloned())
        .current_dir(fixture.home.path())
        .args(["daemon", "stop"])
        .output()
        .expect("run daemon stop");
    assert!(stop.status.success(), "daemon stop failed");

    assert_eq!(
        count_phase_finished_ok(&parent_stderr, "storage_prepare.db_open_lock"),
        1,
        "parent must prepare storage once:\n{parent_stderr}"
    );
    assert_eq!(
        count_phase_finished_ok(&parent_stderr, "host_init.db_open_lock"),
        0,
        "parent must not run host_init:\n{parent_stderr}"
    );
    assert_eq!(
        count_phase_finished_ok(&child_log, "storage_prepare.db_open_lock"),
        0,
        "cross-process child must not re-run storage_prepare:\n{child_log}"
    );
    assert_eq!(
        count_phase_finished_ok(&child_log, "host_init.db_open_lock"),
        1,
        "cross-process child must run full host_init DB open:\n{child_log}"
    );
    assert_eq!(
        count_phase_finished_ok(&child_log, "host_init.protection_init"),
        1,
        "cross-process child must activate protection in host_init:\n{child_log}"
    );

    // 5. Env marker alone (`HOLON_PRE_SERVER_RUNTIME_PREPARED=1`) must NOT skip validation/migration
    // when starting `holon serve` directly on a fresh/unprepared home.
    let mut env_spoof = Fixture::new(&provider);
    let spoof_addr = free_address();
    env_spoof.stdout = env_spoof.path("spoof.stdout");
    env_spoof.stderr = env_spoof.path("spoof.stderr");
    env_spoof.address = spoof_addr.clone();
    let child = Command::new(holon_bin())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", env_spoof.home.path())
        .env("HOLON_HOME", env_spoof.home.path())
        .env("HOLON_WORKSPACE_DIR", env_spoof.home.path())
        .env("HOLON_SOCKET_PATH", env_spoof.path("run/control.sock"))
        .env("HOLON_PRE_SERVER_RUNTIME_PREPARED", "1")
        .env("RUST_LOG", "info")
        .envs(env_spoof.provider_env.iter().cloned())
        .current_dir(env_spoof.home.path())
        .stdin(Stdio::null())
        .process_group(0)
        .args([
            "serve",
            "--listen",
            &spoof_addr,
            "--token-file",
            "control.token",
            "--web-dist",
            "ui",
            "--desktop-integration=false",
        ])
        .stdout(Stdio::from(File::create(&env_spoof.stdout).unwrap()))
        .stderr(Stdio::from(File::create(&env_spoof.stderr).unwrap()))
        .spawn()
        .expect("spawn serve with PRE_SERVER_PREPARED_ENV");
    env_spoof.child = Some(child);
    let spoof_ready = wait_healthy_ready(&mut env_spoof, &provider);
    assert_eq!(spoof_ready["healthy"], true, "{spoof_ready}");
    stop_serve_gracefully(&mut env_spoof);
    let spoof_logs = env_spoof.diagnostics();
    assert_eq!(
        count_phase_finished_ok(&spoof_logs, "host_init.db_open_lock"),
        1,
        "env marker alone must never skip full host_init DB open & migrate:\n{spoof_logs}"
    );
    assert_eq!(
        count_phase_finished_ok(&spoof_logs, "host_init.schema_migrate"),
        1,
        "{spoof_logs}"
    );
}

fn transient_busy_body(operation: &str, retryable: bool) -> Value {
    json!({
        "code": "runtime_db_busy",
        "retryable": retryable,
        "context": {
            "persistence_certainty": "definitely_not_committed",
            "operation": operation,
        }
    })
}

#[test]
fn transient_publication_busy_probe_retries_until_success() {
    let ok_body = json!({"runtime_db_protection": {"state": "protected"}});
    let responses = vec![
        (503, transient_busy_body("observer publication", true)),
        (503, transient_busy_body("child observer publication", true)),
        (200, ok_body.clone()),
    ];
    let mut calls = 0usize;
    let (status_code, body) = probe_json_retrying_transient_busy(
        RUNTIME_STATUS_PROBE_PATH,
        Duration::from_secs(2),
        Duration::from_millis(1),
        |_remaining| {
            let response = responses
                .get(calls)
                .cloned()
                .expect("probe should stop after success");
            calls += 1;
            Ok(response)
        },
    )
    .expect("transient publication busy should eventually return success");
    assert_eq!(calls, 3);
    assert_eq!(status_code, 200);
    assert_eq!(body, ok_body);
}

#[test]
fn persistent_publication_busy_probe_exhausts_budget_with_original_response() {
    let busy_body = transient_busy_body("child observer publication", true);
    let mut calls = 0usize;
    let started = Instant::now();
    let error = probe_json_retrying_transient_busy(
        RUNTIME_STATUS_PROBE_PATH,
        Duration::from_millis(30),
        Duration::from_millis(5),
        |_remaining| {
            calls += 1;
            Ok((503, busy_body.clone()))
        },
    )
    .expect_err("persistent transient busy must exhaust its bounded budget");
    assert!(
        calls >= 2,
        "expected retries before exhaustion, got {calls}"
    );
    assert!(error.contains("HTTP 503"), "{error}");
    assert!(error.contains("runtime_db_busy"), "{error}");
    assert!(error.contains("child observer publication"), "{error}");
    assert!(error.contains("attempt"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "wall-clock budget must bound waiting"
    );
}

#[test]
fn non_retryable_status_responses_fail_immediately_without_mask() {
    let cases = vec![
        (
            "retryable=false",
            503u16,
            transient_busy_body("child observer publication", false),
        ),
        (
            "different code",
            503,
            json!({
                "code": "runtime_error",
                "retryable": true,
                "context": {
                    "persistence_certainty": "definitely_not_committed",
                    "operation": "child observer publication",
                }
            }),
        ),
        (
            "unexpected operation",
            503,
            transient_busy_body("observer projection", true),
        ),
        (
            "different persistence certainty",
            503,
            json!({
                "code": "runtime_db_busy",
                "retryable": true,
                "context": {
                    "persistence_certainty": "possibly_committed",
                    "operation": "child observer publication",
                }
            }),
        ),
        (
            "non-503 status",
            500,
            transient_busy_body("child observer publication", true),
        ),
    ];
    for (label, expected_status, expected_body) in cases {
        let mut calls = 0usize;
        let (status_code, body) = probe_json_retrying_transient_busy(
            RUNTIME_STATUS_PROBE_PATH,
            Duration::from_secs(1),
            Duration::from_millis(1),
            |_remaining| {
                calls += 1;
                Ok((expected_status, expected_body.clone()))
            },
        )
        .unwrap_or_else(|error| panic!("{label}: must return response unchanged, got {error}"));
        assert_eq!(calls, 1, "{label}: must not retry");
        assert_eq!(status_code, expected_status, "{label}");
        assert_eq!(body, expected_body, "{label}");
    }

    let mut calls = 0usize;
    let error = probe_json_retrying_transient_busy(
        RUNTIME_STATUS_PROBE_PATH,
        Duration::from_secs(1),
        Duration::from_millis(1),
        |_remaining| {
            calls += 1;
            Err("connection reset".to_string())
        },
    )
    .expect_err("transport errors must propagate immediately");
    assert_eq!(calls, 1);
    assert_eq!(error, "connection reset");
}

#[test]
fn backoff_covering_remaining_budget_does_not_retry_probe() {
    let busy_body = transient_busy_body("child observer publication", true);
    let mut calls = 0usize;
    let error = probe_json_retrying_transient_busy(
        RUNTIME_STATUS_PROBE_PATH,
        Duration::from_millis(25),
        Duration::from_secs(1),
        |_remaining| {
            calls += 1;
            Ok((503, busy_body.clone()))
        },
    )
    .expect_err("expired budget must not start another probe");
    assert_eq!(
        calls, 1,
        "backoff exceeding remaining budget must not send a second probe"
    );
    assert!(error.contains("HTTP 503"), "{error}");
    assert!(error.contains("runtime_db_busy"), "{error}");
    assert!(error.contains("child observer publication"), "{error}");
}

#[test]
fn retry_probe_timeout_is_bounded_by_remaining_budget() {
    let busy_body = transient_busy_body("child observer publication", true);
    let budget = Duration::from_millis(200);
    let mut observed = Vec::new();
    let error = probe_json_retrying_transient_busy(
        RUNTIME_STATUS_PROBE_PATH,
        budget,
        Duration::from_millis(1),
        |remaining| {
            observed.push(remaining);
            if observed.len() == 1 {
                Ok((503, busy_body.clone()))
            } else {
                thread::sleep(remaining);
                Err("request timed out".to_string())
            }
        },
    )
    .expect_err("retry consuming its remaining budget must fail");
    assert_eq!(observed.len(), 2);
    assert!(observed[0] <= budget && !observed[0].is_zero());
    assert!(
        observed[1] <= observed[0] && !observed[1].is_zero(),
        "retry timeout must be bounded by remaining budget: {observed:?}"
    );
    assert!(error.contains("HTTP 503"), "{error}");
    assert!(error.contains("runtime_db_busy"), "{error}");
    assert!(error.contains("child observer publication"), "{error}");
    assert!(error.contains("request timed out"), "{error}");
}
