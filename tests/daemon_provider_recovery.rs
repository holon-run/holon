//! Compiled-daemon provider recovery regressions for #3484, #3766 and #5011.
//!
//! These tests spawn the real `holon serve` binary against local mock
//! providers to prove, at process level:
//! - a provider cooldown park is durable across process death (SIGKILL) and
//!   the restarted daemon resumes the parked input on schedule, without any
//!   new message arriving;
//! - while the primary provider cools down, a healthy configured fallback is
//!   used and nothing is parked;
//! - a task-result continuation that is parked during cooldown recovers the
//!   same way, covering an isolated equivalent of "tool result arrives while
//!   the chain cools", not a replay of a production database;
//! - an agent override survives payment failure, while real fallback dispatch
//!   and tool continuation agree with the recovery audit;
//! - exhausted payment candidates park within the existing dispatch budget
//!   and do not dispatch or create model turns before the deadline on restart;
//! - explicit context overflow after tool use permits one smaller POST in the
//!   same turn, or a local handoff on a second rejection.
//!
//! Every invocation has its own home, socket, environment, process group,
//! and mock provider ports. No real provider or network endpoint is used.

#![cfg(unix)]

use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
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

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

const TOKEN: &str = "provider-recovery-test-secret-not-an-operator-token";
const AGENT_ID: &str = "main";
const DEADLINE: Duration = Duration::from_secs(120);
const PARK_WINDOW: Duration = Duration::from_secs(6);
/// A daemon restart can remove the listener or leave a publication pending
/// between readiness and the next request. Both retry within this budget.
/// Once it is spent the probe failure still fails the
/// test loudly, so a real regression is never hidden by the retry. The HTTP
/// client times one request out after 10s, so a loaded CI runner needs room
/// for several consecutive slow attempts; 60s stays well below the test-wide
/// DEADLINE while keeping exhaustion loud (#3916).
const STATUS_PROBE_BUDGET: Duration = Duration::from_secs(60);

fn holon_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_holon")
        .map(PathBuf::from)
        .or_else(|| option_env!("CARGO_BIN_EXE_holon").map(PathBuf::from))
        .expect("Cargo must provide the compiled holon binary")
}

// Instrumented daemon startup can be slow on CI. Serialize only this test
// executable; isolation never depends on shared mutable process state.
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum MockMode {
    /// Agent bootstrap completes before the measured recovery scenario.
    Initialize,
    /// Every model request receives HTTP 429 without a Retry-After hint.
    RateLimited,
    /// The spending-limit response must not be retried on the same candidate.
    PaymentRequired,
    /// Invalid credentials must not loop the recovery chain.
    Unauthorized,
    /// Every model request receives a successful completion.
    Success,
}

struct MockState {
    mode: MockMode,
    /// The task-result scenario emits exactly one tool call before cooling.
    tool_call_pending: bool,
    wait_call_pending: bool,
    probe_command: Option<String>,
    task_id: Option<String>,
    context_recovery: Option<ContextRecoveryMock>,
}

const CONTEXT_PROBE_CALLS: [&str; 3] = [
    "context-probe-first",
    "context-probe-middle",
    "context-probe-tail",
];
const CONTEXT_TAIL_RESULT: &str = "context-probe-visible-tail-result";
const CONTEXT_RECOVERED: &str = "context-recovery-successful-final";

#[derive(Clone, Copy)]
enum ContextRecoveryCase {
    RetrySucceeds,
    RetryRejected,
    Calibration { reported_input_tokens: u64 },
}

#[derive(Debug)]
struct ContextPost {
    path: String,
    bytes: usize,
    stream: Option<bool>,
    tool_calls: [bool; CONTEXT_PROBE_CALLS.len()],
    tool_results: [bool; CONTEXT_PROBE_CALLS.len()],
    tail_result: bool,
}

struct ContextRecoveryMock {
    case: ContextRecoveryCase,
    counter: PathBuf,
    posts: Vec<ContextPost>,
}

impl ContextRecoveryMock {
    fn handle(&mut self, stream: &mut TcpStream, path: String, request: &Value, bytes: usize) {
        let item = |kind, id| {
            request["input"].as_array().and_then(|input| {
                input
                    .iter()
                    .find(|item| item["type"] == kind && item["call_id"] == id)
            })
        };
        let step = self.posts.len();
        let responses = path.ends_with("/responses");
        self.posts.push(ContextPost {
            path,
            bytes,
            stream: request["stream"].as_bool(),
            tool_calls: CONTEXT_PROBE_CALLS.map(|id| item("function_call", id).is_some()),
            tool_results: CONTEXT_PROBE_CALLS.map(|id| item("function_call_output", id).is_some()),
            tail_result: item("function_call_output", CONTEXT_PROBE_CALLS[2])
                .is_some_and(|output| json_contains(output, CONTEXT_TAIL_RESULT)),
        });
        if !responses {
            write_mock_response(stream, 404, "Not Found", "{\"error\":\"not found\"}");
        } else if let Some(id) = CONTEXT_PROBE_CALLS.get(step) {
            let result = if step == CONTEXT_PROBE_CALLS.len() - 1 {
                CONTEXT_TAIL_RESULT
            } else {
                "isolated probe finished"
            };
            let command = format!(
                "set -e; printf '%s\\n' '{id}' >> '{}'; printf '%s' '{result}'",
                self.counter.display()
            );
            // Put bulk in old visible rounds, not in tool output which has its own cap.
            let text = if step == CONTEXT_PROBE_CALLS.len() - 1 {
                "The last probe has a small required result.".to_string()
            } else if matches!(self.case, ContextRecoveryCase::Calibration { .. }) {
                r#"检查完成，结果如下：{"type":"probe","status":"ready"} "#.repeat(500)
            } else {
                "Synthetic detail from an already completed step. ".repeat(512)
            };
            let mut body = openai_probe_body(id, &command, &text, 10_000);
            if let ContextRecoveryCase::Calibration {
                reported_input_tokens,
            } = self.case
            {
                if step + 1 == CONTEXT_PROBE_CALLS.len() {
                    let mut response: Value = serde_json::from_str(&body).unwrap();
                    response["usage"]["input_tokens"] = json!(reported_input_tokens);
                    body = response.to_string();
                }
            }
            write_mock_response(stream, 200, "OK", &body);
        } else {
            let (status, reason, body) = match (self.case, step - CONTEXT_PROBE_CALLS.len()) {
                (ContextRecoveryCase::Calibration { .. }, _) => {
                    (200, "OK", openai_text_body(CONTEXT_RECOVERED))
                }
                (ContextRecoveryCase::RetrySucceeds, 0) => (
                    400,
                    "Bad Request",
                    r#"{"error":{"code":"context_length_exceeded","message":"The requested token count was 50001 (limit: 50000)."}}"#.to_string(),
                ),
                (ContextRecoveryCase::RetryRejected, 0 | 1) => (
                    400,
                    "Bad Request",
                    // This is a plain HTTP error body with no structured provider code.
                    "This request exceeds the maximum context length for the model.".to_string(),
                ),
                (_, 1) => (200, "OK", openai_text_body(CONTEXT_RECOVERED)),
                _ => (200, "OK", openai_text_body("unexpected third recovery request")),
            };
            write_mock_response(stream, status, reason, &body);
        }
    }
}

struct MockStats {
    rate_limited: AtomicUsize,
    payment_required: AtomicUsize,
    unauthorized: AtomicUsize,
    success: AtomicUsize,
    last_success_at: Mutex<Option<DateTime<Utc>>>,
    requested_models: Mutex<Vec<String>>,
}

impl MockStats {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            rate_limited: AtomicUsize::new(0),
            payment_required: AtomicUsize::new(0),
            unauthorized: AtomicUsize::new(0),
            success: AtomicUsize::new(0),
            last_success_at: Mutex::new(None),
            requested_models: Mutex::new(Vec::new()),
        })
    }
}

struct MockProvider {
    address: String,
    state: Arc<Mutex<MockState>>,
    stats: Arc<MockStats>,
}

impl MockProvider {
    fn start(initial_mode: MockMode, final_text: &'static str, tool_call_first: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock provider listener");
        let address = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(MockState {
            mode: initial_mode,
            tool_call_pending: tool_call_first,
            wait_call_pending: false,
            probe_command: None,
            task_id: None,
            context_recovery: None,
        }));
        let stats = MockStats::new();
        let thread_state = state.clone();
        let thread_stats = stats.clone();
        thread::spawn(move || {
            for connection in listener.incoming() {
                let Ok(mut stream) = connection else { continue };
                let state = thread_state.clone();
                let stats = thread_stats.clone();
                thread::spawn(move || {
                    handle_mock_connection(&mut stream, &state, &stats, final_text);
                });
            }
        });
        Self {
            address,
            state,
            stats,
        }
    }

    fn set_mode(&self, mode: MockMode) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .mode = mode;
    }

    fn rate_limited_hits(&self) -> usize {
        self.stats.rate_limited.load(Ordering::SeqCst)
    }

    fn payment_required_hits(&self) -> usize {
        self.stats.payment_required.load(Ordering::SeqCst)
    }

    fn unauthorized_hits(&self) -> usize {
        self.stats.unauthorized.load(Ordering::SeqCst)
    }

    fn requested_models(&self) -> Vec<String> {
        self.stats.requested_models.lock().unwrap().clone()
    }

    fn reset_hits(&self) {
        self.stats.rate_limited.store(0, Ordering::SeqCst);
        self.stats.payment_required.store(0, Ordering::SeqCst);
        self.stats.unauthorized.store(0, Ordering::SeqCst);
        self.stats.success.store(0, Ordering::SeqCst);
        *self.stats.last_success_at.lock().unwrap() = None;
        self.stats.requested_models.lock().unwrap().clear();
    }

    fn arm_tool_call(&self, counter: PathBuf) {
        let mut state = self.state.lock().unwrap();
        state.tool_call_pending = true;
        state.probe_command = Some(format!(
            "set -e; printf 'ran\\n' >> '{}'; sleep 2; printf task-result-recovery-tool-ran",
            counter.display()
        ));
    }

    fn success_hits(&self) -> usize {
        self.stats.success.load(Ordering::SeqCst)
    }

    fn task_id(&self) -> String {
        self.state
            .lock()
            .unwrap()
            .task_id
            .clone()
            .expect("mock must observe the real promoted task id")
    }

    fn last_success_at(&self) -> Option<DateTime<Utc>> {
        *self
            .stats
            .last_success_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn openai_text_body(text: &str) -> String {
    json!({
        "status": "completed",
        "usage": { "input_tokens": 3, "output_tokens": 1 },
        "output": [
            { "type": "message", "content": [{ "type": "output_text", "text": text }] }
        ]
    })
    .to_string()
}

fn openai_tool_call_body(command: &str) -> String {
    openai_probe_body("call_recovery_probe", command, "running the probe", 0)
}

fn openai_probe_body(call_id: &str, command: &str, text: &str, yield_time_ms: u64) -> String {
    json!({
        "status": "completed",
        "usage": { "input_tokens": 5, "output_tokens": 2 },
        "output": [
            { "type": "message", "content": [{ "type": "output_text", "text": text }] },
            {
                "type": "function_call",
                "call_id": call_id,
                "name": "ExecCommand",
                "arguments": json!({
                    "cmd": command,
                    "yield_time_ms": yield_time_ms
                }).to_string()
            }
        ]
    })
    .to_string()
}

fn find_task_id(value: &Value) -> Option<String> {
    match value {
        Value::Object(fields) => fields
            .get("task_id")
            .and_then(Value::as_str)
            .filter(|id| id.starts_with("task_"))
            .map(str::to_owned)
            .or_else(|| fields.values().find_map(find_task_id)),
        Value::Array(items) => items.iter().rev().find_map(find_task_id),
        Value::String(text) => serde_json::from_str::<Value>(text)
            .ok()
            .as_ref()
            .and_then(find_task_id)
            .or_else(|| {
                // The model-visible command receipt is rendered prose, not JSON.
                text.split("task_").skip(1).find_map(|suffix| {
                    let id: String = suffix.chars().take_while(char::is_ascii_hexdigit).collect();
                    (id.len() >= 12).then(|| format!("task_{id}"))
                })
            }),
        _ => None,
    }
}

fn openai_wait_body(task_id: &str) -> String {
    json!({
        "status": "completed",
        "output": [{
            "type": "function_call",
            "call_id": "wait_recovery_probe",
            "name": "WaitFor",
            "arguments": json!({
                "wake": "task_result",
                "resource": task_id,
                "delivery": "silent",
                "reason": "wait for the isolated recovery probe"
            }).to_string()
        }]
    })
    .to_string()
}

fn anthropic_text_body(text: &str) -> String {
    json!({
        "content": [{ "type": "text", "text": text }],
        "stop_reason": "end_turn",
        "usage": { "input_tokens": 4, "output_tokens": 2 }
    })
    .to_string()
}

fn rate_limited_body() -> &'static str {
    "{\"error\":{\"message\":\"mock rate limit\",\"type\":\"rate_limit_error\"}}"
}

fn anthropic_tool_body(name: &str, id: &str, input: Value) -> String {
    json!({
        "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 5, "output_tokens": 2 }
    })
    .to_string()
}

fn handle_mock_connection(
    stream: &mut TcpStream,
    state: &Mutex<MockState>,
    stats: &MockStats,
    final_text: &str,
) {
    let Some((path, request, bytes)) = read_http_request(stream) else {
        return;
    };
    let mut state = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(recovery) = state.context_recovery.as_mut() {
        recovery.handle(stream, path, &request, bytes);
        return;
    }
    let openai = path.ends_with("/responses");
    let anthropic = path.ends_with("/messages");
    if !openai && !anthropic {
        write_mock_response(stream, 404, "Not Found", "{\"error\":\"not found\"}");
        return;
    }
    stats.requested_models.lock().unwrap().push(
        request["model"]
            .as_str()
            .expect("real provider request must include its model")
            .to_owned(),
    );
    if state.tool_call_pending {
        state.tool_call_pending = false;
        state.wait_call_pending = true;
        stats.success.fetch_add(1, Ordering::SeqCst);
        *stats
            .last_success_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Utc::now());
        let command = state.probe_command.as_deref().unwrap();
        let body = if openai {
            openai_tool_call_body(command)
        } else {
            anthropic_tool_body(
                "ExecCommand",
                "call_recovery_probe",
                json!({ "cmd": command, "yield_time_ms": 0 }),
            )
        };
        write_mock_response(stream, 200, "OK", &body);
        return;
    }
    if state.wait_call_pending {
        let output = if openai {
            request["input"].as_array().and_then(|input| {
                input.iter().rev().find(|item| {
                    item["type"] == "function_call_output"
                        && item["call_id"] == "call_recovery_probe"
                })
            })
        } else {
            request["messages"].as_array().and_then(|messages| {
                messages.iter().rev().find_map(|message| {
                    message["content"].as_array().and_then(|content| {
                        content.iter().find(|item| {
                            item["type"] == "tool_result"
                                && item["tool_use_id"] == "call_recovery_probe"
                        })
                    })
                })
            })
        }
        .expect("request must contain the probe command receipt");
        let task_id = find_task_id(output).expect("background command must return a real task id");
        state.task_id = Some(task_id.clone());
        state.wait_call_pending = false;
        stats.success.fetch_add(1, Ordering::SeqCst);
        *stats.last_success_at.lock().unwrap() = Some(Utc::now());
        let body = if openai {
            openai_wait_body(&task_id)
        } else {
            anthropic_tool_body(
                "WaitFor",
                "wait_recovery_probe",
                json!({
                    "wake": "task_result",
                    "resource": task_id,
                    "delivery": "silent",
                    "reason": "wait for the isolated recovery probe"
                }),
            )
        };
        write_mock_response(stream, 200, "OK", &body);
        return;
    }
    match state.mode {
        MockMode::RateLimited => {
            stats.rate_limited.fetch_add(1, Ordering::SeqCst);
            write_mock_response(stream, 429, "Too Many Requests", rate_limited_body());
        }
        MockMode::PaymentRequired => {
            stats.payment_required.fetch_add(1, Ordering::SeqCst);
            write_mock_response(
                stream,
                402,
                "Payment Required",
                "{\"error\":{\"code\":\"personal-team-blocked:spending-limit\",\"message\":\"You have reached your spending limit\"}}",
            );
        }
        MockMode::Unauthorized => {
            stats.unauthorized.fetch_add(1, Ordering::SeqCst);
            write_mock_response(
                stream,
                401,
                "Unauthorized",
                "{\"error\":{\"code\":\"invalid_api_key\",\"message\":\"Incorrect API key provided\"}}",
            );
        }
        MockMode::Initialize | MockMode::Success => {
            stats.success.fetch_add(1, Ordering::SeqCst);
            *stats
                .last_success_at
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Utc::now());
            let text = if state.mode == MockMode::Initialize {
                "provider-recovery-initialized"
            } else {
                final_text
            };
            let body = if openai {
                openai_text_body(text)
            } else {
                anthropic_text_body(text)
            };
            write_mock_response(stream, 200, "OK", &body);
        }
    }
}

/// Reads the POST path, parsed JSON body and original byte length without logging contents.
fn read_http_request(stream: &mut TcpStream) -> Option<(String, Value, usize)> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split_whitespace();
    if request_line.next()? != "POST" {
        return None;
    }
    let path = request_line.next()?.to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let body_start = header_end + 4;
    if content_length > 4 * 1024 * 1024 {
        return None;
    }
    while buf.len() < body_start + content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..read]);
    }
    let body = serde_json::from_slice(&buf[body_start..body_start + content_length]).ok()?;
    Some((path, body, content_length))
}

fn write_mock_response(stream: &mut TcpStream, status: u16, reason: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

struct ProcessGroup {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl ProcessGroup {
    fn kill(&mut self) {
        // SAFETY: Command::process_group(0) created this private group. Signal
        // the group, not a PID recovered from untrusted runtime metadata.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.wait();
    }

    fn diagnostics(&self) -> String {
        format!(
            "{}\n{}",
            fs::read_to_string(&self.stdout).unwrap_or_default(),
            fs::read_to_string(&self.stderr).unwrap_or_default()
        )
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

struct Fixture {
    processes: Vec<ProcessGroup>,
    home: tempfile::TempDir,
    provider_env: Vec<(String, String)>,
    client: reqwest::blocking::Client,
}

struct ParkedInput {
    message_id: String,
    not_before: DateTime<Utc>,
    source: Value,
    chain_fingerprint: String,
    episode_key: String,
    reason: String,
}

/// Why one agent status probe did not produce a payload.
enum StatusProbeFailure {
    /// The listener was unreachable during a possible restart window.
    Transport(String),
    /// A declared transient observer publication is not ready yet.
    Publication,
    /// The daemon answered, but not with a usable status payload. This is a
    /// deterministic answer and must stay loud.
    Response(String),
}

/// Intentional `detail=full` exception (#5336): this suite asserts the
/// full-only `agent.model_override` field. Migrate to compact status plus
/// `GET /api/agents/{id}/model` when the override assertions move.
fn agent_status_path() -> String {
    format!("/api/agents/{AGENT_ID}/status?detail=full")
}

/// Keep failure output bounded: the full status payload can be large.
fn bounded(text: &str) -> String {
    const LIMIT: usize = 2_000;
    if text.len() <= LIMIT {
        return text.to_string();
    }
    let mut end = LIMIT;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated]", &text[..end])
}

impl Fixture {
    fn new(provider_env: Vec<(String, String)>) -> Self {
        let home = tempfile::tempdir().expect("isolated HOLON_HOME");
        fs::create_dir_all(home.path().join("ui")).unwrap();
        fs::write(home.path().join("ui/index.html"), "provider-recovery-ui").unwrap();
        fs::write(home.path().join("control.token"), TOKEN).unwrap();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("blocking HTTP client");
        Self {
            processes: Vec::new(),
            home,
            provider_env,
            client,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn database(&self) -> Connection {
        let db = Connection::open_with_flags(
            self.path("state/runtime.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open isolated runtime database read-only");
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        db
    }

    fn parked_inputs(&self) -> Vec<ParkedInput> {
        let db = self.database();
        let mut query = db
            .prepare(
                "SELECT p.message_id, p.not_before,
                        (SELECT m.payload_json FROM messages m
                         WHERE m.message_id = p.message_id ORDER BY m.rowid DESC LIMIT 1),
                        p.chain_fingerprint, p.episode_key, p.reason
                 FROM provider_queue_parking p WHERE p.agent_id = ?1",
            )
            .unwrap();
        query
            .query_map([AGENT_ID], |row| {
                let deadline: String = row.get(1)?;
                let source: String = row.get(2)?;
                Ok(ParkedInput {
                    message_id: row.get(0)?,
                    not_before: DateTime::parse_from_rfc3339(&deadline)
                        .unwrap()
                        .with_timezone(&Utc),
                    source: serde_json::from_str(&source).unwrap(),
                    chain_fingerprint: row.get(3)?,
                    episode_key: row.get(4)?,
                    reason: row.get(5)?,
                })
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    fn assert_park_retained(&self, expected: &ParkedInput) {
        let inputs = self.parked_inputs();
        let actual = inputs
            .iter()
            .find(|input| input.message_id == expected.message_id)
            .expect("restart must retain the same parked source");
        assert_eq!(
            actual.not_before, expected.not_before,
            "restart must not extend the deadline"
        );
        // Sources may carry private context; never print their complete payload.
        assert!(
            actual.source == expected.source,
            "restart must not replace source evidence"
        );
        assert_eq!(actual.chain_fingerprint, expected.chain_fingerprint);
        assert_eq!(actual.episode_key, expected.episode_key);
        assert_eq!(actual.reason, expected.reason);
    }

    fn turn_count(&self) -> i64 {
        self.database()
            .query_row(
                "SELECT COUNT(*) FROM turn_records WHERE agent_id = ?1",
                [AGENT_ID],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// Read only production-created state; tests never seed or repair recovery.
    fn recovery_snapshot(&self, root_message_id: &str) -> Value {
        let db = self.database();
        let episode: String = db
            .query_row(
                "SELECT json_object(
                    'key', episode_key, 'binding', json(binding_json),
                    'budget_kind', budget_kind, 'revision', revision, 'epoch', epoch,
                    'state', state, 'request_count', request_count,
                    'total_requests', total_requests, 'candidate_cursor', candidate_cursor,
                    'failed_epochs', failed_epochs, 'not_before', not_before,
                    'side_effect_boundary', side_effect_boundary,
                    'opened_at', opened_at, 'updated_at', updated_at)
                 FROM provider_recovery_episodes
                 WHERE json_extract(binding_json, '$.agent_id') = ?1
                   AND json_extract(binding_json, '$.root_message_id') = ?2",
                [AGENT_ID, root_message_id],
                |row| row.get(0),
            )
            .expect("operator root must own a durable recovery episode");
        let episode: Value = serde_json::from_str(&episode).unwrap();
        let mut query = db
            .prepare(
                "SELECT json_object(
                    'request_id', request_id, 'epoch', epoch, 'revision', revision,
                    'scopes', json(scopes_json), 'outcome', outcome,
                    'failed_scope', json(failed_scope_json),
                    'dispatched_at', dispatched_at, 'settled_at', settled_at)
                 FROM provider_recovery_requests WHERE episode_key = ?1 ORDER BY rowid",
            )
            .unwrap();
        let requests = query
            .query_map([episode["key"].as_str().unwrap()], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
            .map(|row| serde_json::from_str::<Value>(&row.unwrap()).unwrap())
            .collect::<Vec<_>>();
        let mut query = db
            .prepare(
                "SELECT json_object(
                    'identity_key', identity_key, 'incident_id', incident_id,
                    'revision', revision, 'consecutive_failures', consecutive_failures,
                    'next_retry_at', next_retry_at, 'last_failure_kind', last_failure_kind,
                    'last_model_ref', last_model_ref, 'opened_at', opened_at,
                    'last_failed_at', last_failed_at, 'resolved_at', resolved_at,
                    'server_not_before', server_not_before, 'probe_token', probe_token,
                    'probe_lease_until', probe_lease_until, 'cooldown_policy', cooldown_policy)
                 FROM provider_candidate_incidents
                 WHERE identity_key IN (
                    SELECT json_extract(failed_scope_json, '$.key')
                    FROM provider_recovery_requests
                    WHERE episode_key = ?1 AND outcome = 'payment_required')
                 ORDER BY identity_key",
            )
            .unwrap();
        let candidates = query
            .query_map([episode["key"].as_str().unwrap()], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
            .map(|row| serde_json::from_str::<Value>(&row.unwrap()).unwrap())
            .collect::<Vec<_>>();
        json!({ "episode": episode, "requests": requests, "candidates": candidates })
    }

    fn assert_payment_ledger(&self, root_message_id: &str, dispatches: usize) -> Value {
        let snapshot = self.recovery_snapshot(root_message_id);
        let episode = &snapshot["episode"];
        assert_eq!(episode["binding"]["root_message_id"], root_message_id);
        assert_eq!(episode["binding"]["agent_id"], AGENT_ID);
        assert!(episode["binding"]["owner"].is_object());
        assert!(episode["binding"]["root_attempt_id"].is_string());
        assert_eq!(
            episode["epoch"], 1,
            "payment failure must not reopen epochs"
        );
        assert_eq!(episode["request_count"].as_u64(), Some(dispatches as u64));
        assert_eq!(episode["total_requests"].as_u64(), Some(dispatches as u64));
        assert!(
            matches!(
                episode["state"].as_str(),
                Some("cooling" | "budget_exhausted")
            ),
            "failed payment episode must not resolve"
        );
        let requests = snapshot["requests"].as_array().unwrap();
        assert_eq!(requests.len(), dispatches);
        for request in requests {
            assert_eq!(request["outcome"], "payment_required");
            assert_eq!(request["failed_scope"]["kind"], "candidate");
            assert!(request["settled_at"].is_string());
        }
        let candidates = snapshot["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), dispatches);
        for candidate in candidates {
            assert_eq!(candidate["consecutive_failures"], 1);
            assert_eq!(candidate["cooldown_policy"], "payment_required");
            assert!(candidate["resolved_at"].is_null());
            let failed_at =
                DateTime::parse_from_rfc3339(candidate["last_failed_at"].as_str().unwrap())
                    .unwrap();
            let retry_at =
                DateTime::parse_from_rfc3339(candidate["next_retry_at"].as_str().unwrap()).unwrap();
            let delay = retry_at - failed_at;
            assert!(
                delay >= chrono::Duration::minutes(15) && delay <= chrono::Duration::seconds(990),
                "first payment failure must retain the 15-minute floor plus at most 10% jitter"
            );
        }
        snapshot
    }

    fn assert_auth_ledger(&self, root_message_id: &str, dispatches: usize) -> Value {
        let snapshot = self.recovery_snapshot(root_message_id);
        let episode = &snapshot["episode"];
        assert_eq!(episode["binding"]["root_message_id"], root_message_id);
        assert_eq!(episode["binding"]["agent_id"], AGENT_ID);
        assert_eq!(
            episode["epoch"], 1,
            "deterministic auth failure must not reopen epochs"
        );
        assert_eq!(episode["request_count"].as_u64(), Some(dispatches as u64));
        assert_eq!(episode["total_requests"].as_u64(), Some(dispatches as u64));
        assert!(
            matches!(
                episode["state"].as_str(),
                Some("cooling" | "budget_exhausted")
            ),
            "failed auth episode must not resolve"
        );
        let requests = snapshot["requests"].as_array().unwrap();
        assert_eq!(requests.len(), dispatches);
        let db = self.database();
        for request in requests {
            assert_eq!(request["outcome"], "auth_failure");
            assert!(
                matches!(
                    request["failed_scope"]["kind"].as_str(),
                    Some("quota" | "route_throttle")
                ),
                "auth failure must isolate the credential scope, got {:?}",
                request["failed_scope"]["kind"]
            );
            assert!(request["settled_at"].is_string());
            let key = request["failed_scope"]["key"].as_str().unwrap();
            let table = match request["failed_scope"]["kind"].as_str().unwrap() {
                "quota" => "provider_quota_incidents",
                _ => "provider_route_throttle_incidents",
            };
            let (failures, policy, retry_at, failed_at, resolved): (
                i64,
                String,
                String,
                String,
                Option<String>,
            ) = db
                .query_row(
                    &format!(
                        "SELECT consecutive_failures, cooldown_policy, next_retry_at,
                                last_failed_at, resolved_at
                         FROM {table} WHERE identity_key = ?1"
                    ),
                    [key],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .expect("auth failure must persist a credential cooldown incident");
            assert_eq!(failures, 1);
            assert_eq!(policy, "credential");
            assert!(resolved.is_none());
            let delay = DateTime::parse_from_rfc3339(&retry_at).unwrap()
                - DateTime::parse_from_rfc3339(&failed_at).unwrap();
            assert!(
                delay >= chrono::Duration::minutes(15) && delay <= chrono::Duration::seconds(990),
                "first auth failure must retain the 15-minute floor plus at most 10% jitter"
            );
        }
        snapshot
    }

    fn assert_source_processed(&self, message_id: &str) {
        let status: String = self
            .database()
            .query_row(
                "SELECT status FROM queue_entries WHERE agent_id = ?1 AND message_id = ?2",
                [AGENT_ID, message_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            status, "processed",
            "parked input must reach a queue terminal"
        );
    }

    fn assert_task_source(&self, parked: &ParkedInput, task_id: &str) -> String {
        let db = self.database();
        let mut source = parked.source.clone();
        for _ in 0..16 {
            if source["task_id"].as_str() == Some(task_id) {
                assert_eq!(source["kind"], "task_result");
                return source["id"].as_str().unwrap().to_owned();
            }
            let Some(parent) = source["source_refs"]["source_message_id"].as_str() else {
                panic!(
                    "recovery lineage lacks the exact task result: kind={}, task_id={}",
                    source["kind"], source["task_id"]
                );
            };
            let payload: String = db
                .query_row(
                    "SELECT payload_json FROM messages WHERE message_id = ?1 ORDER BY rowid DESC LIMIT 1",
                    [parent],
                    |row| row.get(0),
                )
                .expect("recovery predecessor must be durable");
            source = serde_json::from_str(&payload).unwrap();
        }
        panic!("recovery lineage exceeds the test's bound");
    }

    fn task_settlement(&self, task_id: &str) -> Value {
        let db = self.database();
        let task: String = db
            .query_row(
                "SELECT payload_json FROM tasks WHERE task_id = ?1",
                [task_id],
                |row| row.get(0),
            )
            .unwrap();
        let task: Value = serde_json::from_str(&task).unwrap();
        assert_eq!(task["agent_id"], AGENT_ID);
        assert_eq!(
            task["status"],
            "completed",
            "mock command task error: {}; output failure: {}; {}",
            task["detail"]["error"],
            task["detail"]["output_capture"]["failure_code"],
            bounded(&self.all_diagnostics())
        );
        let mut query = db
            .prepare("SELECT payload_json FROM task_result_settlements WHERE task_id = ?1")
            .unwrap();
        let settlements = query
            .query_map([task_id], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            settlements.len(),
            1,
            "one task must have one result identity"
        );
        let settlement: Value = serde_json::from_str(&settlements[0]).unwrap();
        assert_eq!(settlement["agent_id"], task["agent_id"]);
        assert_eq!(settlement["work_item_id"], task["work_item_id"]);
        settlement
    }

    fn wait_input_completed(&self, message_id: &str) {
        self.wait_input_completed_until(message_id, Instant::now() + DEADLINE);
    }

    fn wait_input_completed_until(&self, message_id: &str, deadline: Instant) {
        self.wait_input_terminal_until(message_id, "completed", deadline);
    }

    fn wait_input_terminal_until(&self, message_id: &str, terminal_kind: &str, deadline: Instant) {
        loop {
            let terminal_count: i64 = self
                .database()
                .query_row(
                    "SELECT COUNT(*) FROM turn_records
                     WHERE agent_id = ?1 AND trigger_message_id = ?2
                       AND terminal_kind = ?3",
                    [AGENT_ID, message_id, terminal_kind],
                    |row| row.get(0),
                )
                .unwrap();
            let status: String = self
                .database()
                .query_row(
                    "SELECT status FROM queue_entries WHERE agent_id = ?1 AND message_id = ?2",
                    [AGENT_ID, message_id],
                    |row| row.get(0),
                )
                .unwrap();
            if terminal_count > 0 && status == "processed" {
                assert_eq!(terminal_count, 1, "input must settle only once");
                self.assert_source_processed(message_id);
                return;
            }
            if status == "dropped" || Instant::now() >= deadline {
                let db = self.database();
                let mut query = db
                    .prepare(
                        "SELECT turn_id, terminal_kind FROM turn_records
                         WHERE agent_id = ?1 AND trigger_message_id = ?2",
                    )
                    .unwrap();
                let turns = query
                    .query_map([AGENT_ID, message_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                    })
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                let rejection: Option<String> = db
                    .query_row(
                        "SELECT (SELECT json_extract(data_json, '$.data.reason')
                         FROM audit_events WHERE agent_id = ?1
                         AND kind = 'scheduler_authority_input_rejected'
                         AND json_extract(data_json, '$.data.message_id') = ?2
                         ORDER BY event_seq DESC LIMIT 1)",
                        [AGENT_ID, message_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                panic!(
                    "input did not reach {terminal_kind}: source={message_id}, matching_turns={terminal_count}, queue_status={status}, rejection={rejection:?}, turns={turns:?}"
                );
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn assert_admitted_once(&self, message_id: &str) {
        let count: i64 = self
            .database()
            .query_row(
                "SELECT COUNT(*) FROM execution_protocol_attempts
             WHERE agent_id = ?1 AND json_extract(payload_json, '$.source_message_id') = ?2",
                [AGENT_ID, message_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            count, 1,
            "source must have one canonical execution admission"
        );
    }

    fn spawn_serve(&mut self) -> (usize, String) {
        let address = free_address();
        let index = self.processes.len();
        let stdout = self.path(&format!("serve-{index}.stdout"));
        let stderr = self.path(&format!("serve-{index}.stderr"));
        let mut command = Command::new(holon_bin());
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_WORKSPACE_DIR", self.home.path())
            .env("HOLON_SOCKET_PATH", self.path("run/control.sock"))
            .env("HOLON_AGENT_ID", AGENT_ID)
            .env("HOLON_DAEMON_START_TIMEOUT_SECS", "60")
            .env(
                "RUST_LOG",
                "info,holon::agent_summary=debug,holon::resource_refresh=debug",
            )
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
            .stdout(Stdio::from(File::create(&stdout).unwrap()))
            .stderr(Stdio::from(File::create(&stderr).unwrap()));
        let child = command
            .spawn()
            .expect("spawn isolated compiled holon serve");
        self.processes.push(ProcessGroup {
            child,
            stdout,
            stderr,
        });
        self.wait_healthy(index, &address, DEADLINE);
        (index, address)
    }

    fn wait_healthy(&mut self, index: usize, address: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            assert!(
                self.processes[index]
                    .child
                    .try_wait()
                    .expect("poll serve")
                    .is_none(),
                "serve exited before becoming healthy:\n{}",
                self.processes[index].diagnostics()
            );
            // #4713: the status endpoint answers during the listen-first
            // startup window too, so readiness means `healthy: true`, not
            // merely "an object answered".
            if let Some(status) = self.try_get(address, "/api/control/runtime/status") {
                if status.is_object() && status["healthy"] == true {
                    return;
                }
            }
            assert!(
                Instant::now() < deadline,
                "serve did not become healthy:\n{}",
                self.processes[index].diagnostics()
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn kill(&mut self, index: usize) {
        self.processes[index].kill();
    }

    fn diagnostics(&self, index: usize) -> String {
        self.processes[index].diagnostics()
    }

    fn try_get(&self, address: &str, path: &str) -> Option<Value> {
        let response = self
            .client
            .get(format!("http://{address}{path}"))
            .bearer_auth(TOKEN)
            .send()
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json().ok()
    }

    /// Probe the agent status endpoint once and classify the outcome.
    ///
    /// A daemon restart can tear the listener down between the readiness probe
    /// and this request, so a transport error here is a timing race rather
    /// than a wrong answer. Declared pending publications are also retryable.
    fn probe_agent_status(&self, address: &str) -> Result<Value, StatusProbeFailure> {
        let path = agent_status_path();
        let response = self
            .client
            .get(format!("http://{address}{path}"))
            .bearer_auth(TOKEN)
            .send()
            .map_err(|error| {
                StatusProbeFailure::Transport(format!(
                    "timeout={}, connect={}, error={error:?}",
                    error.is_timeout(),
                    error.is_connect()
                ))
            })?;
        let http_status = response.status();
        let body = response
            .text()
            .map_err(|error| StatusProbeFailure::Response(format!("body read error: {error}")))?;
        if http_status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            if let Ok(error) = serde_json::from_str::<Value>(&body) {
                if error["retryable"] == true
                    && matches!(
                        error["code"].as_str(),
                        Some("runtime_db_busy" | "projection_stale_unhandled")
                    )
                {
                    return Err(StatusProbeFailure::Publication);
                }
            }
        }
        if !http_status.is_success() {
            return Err(StatusProbeFailure::Response(format!(
                "status={http_status}, body={}",
                bounded(&body)
            )));
        }
        serde_json::from_str(&body).map_err(|error| {
            StatusProbeFailure::Response(format!("JSON error: {error}, body={}", bounded(&body)))
        })
    }

    /// Read the agent status across a daemon restart window.
    ///
    /// Only transport errors and declared pending publications are retried; an
    /// exhausted retry still fails the test with the daemon diagnostics.
    fn wait_for_agent_status(&self, address: &str, budget: Duration) -> Value {
        let deadline = Instant::now() + budget;
        let mut last_error: String;
        loop {
            match self.probe_agent_status(address) {
                Ok(status) => return status,
                Err(StatusProbeFailure::Transport(error)) => {
                    last_error = format!("transport error: {error}");
                }
                Err(StatusProbeFailure::Publication) => {
                    last_error = "observer publication is pending".to_string();
                }
                Err(StatusProbeFailure::Response(error)) => panic!(
                    "GET {} failed: {error}\n{}",
                    agent_status_path(),
                    self.all_diagnostics()
                ),
            }
            if Instant::now() >= deadline {
                panic!(
                    "GET {} kept failing for {budget:?} inside the restart budget: {last_error}\n{}",
                    agent_status_path(),
                    self.all_diagnostics()
                );
            }
            eprintln!("retrying agent status probe after {last_error}");
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Daemon stdout and stderr for every spawned process, with the control
    /// token redacted so failure output stays safe to publish.
    fn all_diagnostics(&self) -> String {
        self.processes
            .iter()
            .map(|process| process.diagnostics().replace(TOKEN, "[redacted]"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn post_prompt(&self, address: &str, text: &str) -> String {
        let response = self
            .client
            .post(format!(
                "http://{address}/api/control/agents/{AGENT_ID}/prompt"
            ))
            .bearer_auth(TOKEN)
            .json(&json!({ "text": text }))
            .send()
            .expect("submit operator prompt");
        assert!(
            response.status().is_success(),
            "prompt rejected: {:?}",
            response.text()
        );
        let receipt: Value = response.json().expect("prompt receipt JSON");
        receipt["message_id"]
            .as_str()
            .expect("prompt receipt message id")
            .to_string()
    }

    fn initialize_agent(&self, address: &str, primary: &MockProvider) {
        let response = self
            .client
            .post(format!(
                "http://{address}/api/control/agents/{AGENT_ID}/create"
            ))
            .bearer_auth(TOKEN)
            .json(&json!({}))
            .send()
            .expect("create isolated test agent");
        assert!(
            response.status().is_success(),
            "agent creation rejected: {:?}",
            response.text()
        );
        wait_for_brief_marker(self, address, "provider-recovery-initialized", DEADLINE);
        primary.reset_hits();
        primary.set_mode(MockMode::RateLimited);
    }

    fn set_primary_override(&self, address: &str) {
        let response = self
            .client
            .post(format!(
                "http://{address}/api/control/agents/{AGENT_ID}/model"
            ))
            .bearer_auth(TOKEN)
            .json(&json!({ "model": "openai@default/gpt-5.4" }))
            .send()
            .expect("set agent model through the production control API");
        assert!(response.status().is_success(), "{:?}", response.text());
        self.assert_primary_override(address, "after setting override");
    }

    fn assert_primary_override(&self, address: &str, phase: &str) {
        let status = self.wait_for_agent_status(address, STATUS_PROBE_BUDGET);
        assert_eq!(status["model"]["source"], "agent_override", "phase={phase}");
        assert_eq!(
            status["agent"]["model_override"], "openai@default/gpt-5.4",
            "phase={phase}"
        );
        let persisted: String = self
            .database()
            .query_row(
                "SELECT json_extract(payload_json, '$.model_override')
                 FROM agent_states WHERE agent_id = ?1",
                [AGENT_ID],
                |row| row.get(0),
            )
            .expect("agent override must remain durable");
        assert_eq!(persisted, "openai@default/gpt-5.4");
    }

    fn assert_one_brief(&self, address: &str, marker: &str) {
        let briefs = self
            .try_get(address, &format!("/api/agents/{AGENT_ID}/briefs?limit=64"))
            .unwrap();
        assert_eq!(
            briefs
                .as_array()
                .unwrap()
                .iter()
                .filter(|brief| brief["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(marker)))
                .count(),
            1,
            "operator result must be delivered exactly once"
        );
    }

    fn events(&self, address: &str) -> Vec<Value> {
        let response = self
            .client
            .get(format!(
                "http://{address}/api/agents/{AGENT_ID}/events?limit=256&order=desc"
            ))
            .bearer_auth(TOKEN)
            .send()
            .expect("HTTP event page request must succeed");
        let status = response.status();
        let body = response.text().expect("HTTP event page body");
        if !status.is_success() {
            let db = self.database();
            let mut query = db
                .prepare(
                    "SELECT e.event_seq, e.kind, q.qualification_state
                     FROM audit_events e
                     LEFT JOIN current_read_qualification q
                       ON q.agent_id=e.agent_id AND q.family='event'
                      AND q.record_id=e.audit_event_id
                     WHERE e.agent_id=?1 ORDER BY e.event_seq DESC LIMIT 32",
                )
                .expect("event qualification diagnostic");
            let events = query
                .query_map([AGENT_ID], |row| {
                    Ok((
                        row.get::<_, u64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })
                .expect("event qualification rows")
                .collect::<Result<Vec<_>, _>>()
                .expect("event qualification values");
            panic!(
                "HTTP event page unavailable: {status}: {body}; event qualifications: {events:?}"
            );
        }
        let page: Value = serde_json::from_str(&body).expect("HTTP event page JSON");
        let events = page["events"]
            .as_array()
            .expect("HTTP event page must contain events");
        for event in events {
            assert!(event["type"].is_string(), "HTTP event type is required");
            assert!(
                event["payload"].is_object(),
                "HTTP event payload is required"
            );
        }
        events.clone()
    }

    fn paused_events(&self, address: &str) -> Vec<Value> {
        self.events(address)
            .into_iter()
            .filter(|event| {
                matches!(
                    event["type"].as_str(),
                    Some("provider_dispatch_paused" | "provider_queue_parked")
                )
            })
            .collect()
    }
}

fn json_contains(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| json_contains(item, needle)),
        Value::Object(fields) => fields.values().any(|item| json_contains(item, needle)),
        _ => false,
    }
}

/// Observe the committed scheduler or dispatch park, not just one event path.
fn wait_for_parked_window(
    fixture: &Fixture,
    address: &str,
    window: Duration,
    timeout: Duration,
) -> ParkedInput {
    let deadline = Instant::now() + timeout;
    loop {
        let paused = fixture.paused_events(address);
        for parked in fixture.parked_inputs() {
            if parked.not_before.signed_duration_since(Utc::now())
                >= chrono::Duration::from_std(window).unwrap()
                && paused.iter().any(|event| {
                    event["payload"]["message_id"] == parked.message_id
                        && event["payload"]["not_before"].as_str().is_some_and(|at| {
                            DateTime::parse_from_rfc3339(at).is_ok_and(|at| at == parked.not_before)
                        })
                })
            {
                return parked;
            }
        }
        assert!(
            Instant::now() < deadline,
            "no committed park window of at least {window:?} appeared; paused events: {paused:#?}\n{}",
            fixture
                .processes
                .iter()
                .map(|process| process.diagnostics())
                .collect::<Vec<_>>()
                .join("\n")
        );
        thread::sleep(Duration::from_millis(250));
    }
}

fn wait_for_brief_marker(fixture: &Fixture, address: &str, marker: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(briefs) =
            fixture.try_get(address, &format!("/api/agents/{AGENT_ID}/briefs?limit=64"))
        {
            if json_contains(&briefs, marker) {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "final brief containing {marker:?} never appeared\n{}",
            fixture
                .processes
                .iter()
                .map(|process| process.diagnostics())
                .collect::<Vec<_>>()
                .join("\n")
        );
        thread::sleep(Duration::from_millis(250));
    }
}

fn primary_env(primary: &MockProvider) -> Vec<(String, String)> {
    vec![
        ("HOLON_MODEL".to_string(), "openai/gpt-5.4".to_string()),
        (
            "OPENAI_API_KEY".to_string(),
            "provider-recovery-test-key".to_string(),
        ),
        (
            "OPENAI_BASE_URL".to_string(),
            format!("http://{}", primary.address),
        ),
    ]
}

fn fallback_env(fallback: &MockProvider) -> Vec<(String, String)> {
    vec![
        (
            "HOLON_MODEL_FALLBACKS".to_string(),
            "anthropic/claude-sonnet-4-6".to_string(),
        ),
        (
            "ANTHROPIC_AUTH_TOKEN".to_string(),
            "provider-recovery-test-key".to_string(),
        ),
        (
            "ANTHROPIC_BASE_URL".to_string(),
            format!("http://{}", fallback.address),
        ),
    ]
}

#[test]
fn payment_required_override_uses_fallback_tools_and_delivers_once() {
    let _lock = server_lock();
    let primary = MockProvider::start(MockMode::Initialize, "primary-must-not-answer", false);
    let fallback = MockProvider::start(MockMode::Success, "payment-fallback-final", false);
    let mut env = primary_env(&primary);
    env.extend(fallback_env(&fallback));
    let mut fixture = Fixture::new(env);
    let (_serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    fixture.set_primary_override(&address);
    primary.set_mode(MockMode::PaymentRequired);
    fallback.arm_tool_call(fixture.path("payment-probe-count"));
    let source = fixture.post_prompt(&address, "run the fallback probe and answer once");

    wait_for_brief_marker(&fixture, &address, "payment-fallback-final", DEADLINE);
    let task_id = fallback.task_id();
    let settlement = fixture.task_settlement(&task_id);
    let result_message_id = settlement["message_id"].as_str().unwrap();
    fixture.wait_input_completed(result_message_id);
    fixture.assert_admitted_once(result_message_id);
    let settlement = fixture.task_settlement(&task_id);
    assert_eq!(settlement["state"], "settled");
    assert_eq!(settlement["disposition"], "model_delivered");
    assert_eq!(
        fs::read_to_string(fixture.path("payment-probe-count")).unwrap(),
        "ran\n",
        "provider recovery must not replay the completed side effect"
    );
    assert_eq!(primary.payment_required_hits(), 1);
    assert_eq!(primary.success_hits(), 0);
    assert_eq!(primary.requested_models(), ["gpt-5.4"]);
    assert_eq!(
        fallback.success_hits(),
        3,
        "the real fallback must receive the tool, exact wait and task-result continuation"
    );
    assert_eq!(
        fallback.requested_models(),
        ["claude-sonnet-4-6"; 3],
        "the HTTP model must agree with the admitted fallback route"
    );
    fixture.assert_primary_override(&address, "after fallback task continuation");
    fixture.assert_one_brief(&address, "payment-fallback-final");
    assert!(fixture.parked_inputs().is_empty());
    assert!(fixture.paused_events(&address).is_empty());

    let events = fixture.events(&address);
    let recovery = events
        .iter()
        .find(|event| {
            event["type"] == "recovery_turn_started"
                && event["payload"]["source_message_id"] == source
        })
        .expect("the failed source must start a canonical recovery turn");
    let payload = &recovery["payload"];
    let selected = "anthropic@default/claude-sonnet-4-6";
    assert_eq!(payload["root_message_id"], source);
    assert_eq!(payload["requested_fallback_model_ref"], selected);
    assert_eq!(payload["admitted_model_ref"], selected);
    assert_eq!(payload["fallback_model_ref"], selected);
    assert!(payload["reselection_reason"].is_null());
    let recovery_message_id = payload["message_id"].as_str().unwrap();
    let trigger: String = fixture
        .database()
        .query_row(
            "SELECT trigger_message_id FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
            [AGENT_ID, payload["turn_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(trigger, recovery_message_id);
    fixture.assert_source_processed(recovery_message_id);
    fixture.assert_admitted_once(recovery_message_id);

    let lineage = events
        .iter()
        .filter(|event| {
            event["type"] == "lineage_selected"
                && event["event_seq"].as_u64() > recovery["event_seq"].as_u64()
        })
        .min_by_key(|event| event["event_seq"].as_u64())
        .expect("recovery must select a provider lineage");
    assert_eq!(
        lineage["payload"]["model_override"],
        "openai@default/gpt-5.4"
    );
    assert_eq!(lineage["payload"]["recovery_fallback_model"], selected);
    assert_eq!(lineage["payload"]["model"]["active_model"], selected);
    assert_eq!(
        lineage["payload"]["model"]["effective_model"],
        "openai@default/gpt-5.4"
    );
    assert_eq!(lineage["payload"]["model"]["fallback_active"], true);
    let promoted = events
        .iter()
        .filter(|event| {
            event["type"] == "pending_model_promoted"
                && event["event_seq"].as_u64() > lineage["event_seq"].as_u64()
        })
        .min_by_key(|event| event["event_seq"].as_u64())
        .expect("the selected fallback must be promoted before real dispatch");
    assert_eq!(promoted["payload"]["fallback_model"], selected);

    let ledger = fixture.recovery_snapshot(&source);
    assert_eq!(
        ledger["episode"]["binding"]["root_attempt_id"],
        payload["predecessor_attempt_id"]
    );
    let requests = ledger["requests"].as_array().unwrap();
    assert_eq!(requests[0]["outcome"], "payment_required");
    assert_eq!(requests[0]["failed_scope"]["kind"], "candidate");
    assert!(
        requests
            .iter()
            .skip(1)
            .any(|request| request["outcome"] == "available_response"),
        "a logged promotion is insufficient without a settled real fallback response"
    );
}

#[test]
fn payment_required_chain_parks_within_budget_and_restart_preserves_deadline() {
    let _lock = server_lock();
    let primary = MockProvider::start(MockMode::Initialize, "primary-must-not-answer", false);
    let fallback =
        MockProvider::start(MockMode::PaymentRequired, "fallback-must-not-answer", false);
    let mut env = primary_env(&primary);
    env.extend(fallback_env(&fallback));
    let mut fixture = Fixture::new(env);
    let (serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    fixture.set_primary_override(&address);
    primary.set_mode(MockMode::PaymentRequired);
    let initial_turns = fixture.turn_count();
    let source = fixture.post_prompt(&address, "park the exhausted payment recovery");
    let deadline = Instant::now() + DEADLINE;
    let parked = loop {
        let dispatches = primary.requested_models().len() + fallback.requested_models().len();
        assert!(
            dispatches <= 3,
            "payment recovery must park within the existing epoch budget, not at lineage depth 64"
        );
        assert!(
            fixture.turn_count() - initial_turns <= 3,
            "exhausted candidates must not create empty model turns"
        );
        let paused = fixture.paused_events(&address);
        if let Some(parked) = fixture.parked_inputs().into_iter().find(|parked| {
            parked.not_before.signed_duration_since(Utc::now())
                >= chrono::Duration::from_std(PARK_WINDOW).unwrap()
                && paused.iter().any(|event| {
                    event["payload"]["message_id"] == parked.message_id
                        && event["payload"]["not_before"].as_str().is_some_and(|at| {
                            DateTime::parse_from_rfc3339(at).is_ok_and(|at| at == parked.not_before)
                        })
                })
        }) {
            break parked;
        }
        assert!(
            Instant::now() < deadline,
            "payment candidates never reached a committed park:\n{}",
            fixture.diagnostics(serve)
        );
        thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(primary.payment_required_hits(), 1);
    assert_eq!(fallback.payment_required_hits(), 1);
    assert_eq!(primary.requested_models(), ["gpt-5.4"]);
    assert_eq!(fallback.requested_models(), ["claude-sonnet-4-6"]);
    let snapshot = fixture.assert_payment_ledger(&source, 2);
    assert_eq!(parked.episode_key, snapshot["episode"]["key"]);
    assert_eq!(
        parked.chain_fingerprint,
        snapshot["episode"]["binding"]["chain_fingerprint"]
    );
    assert_eq!(snapshot["episode"]["budget_kind"], "operator");
    let turns = fixture.turn_count();
    assert!(turns - initial_turns <= 3);
    fixture.assert_primary_override(&address, "after payment park");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(fixture.recovery_snapshot(&source), snapshot);

    fixture.kill(serve);
    let (_resumed, address) = fixture.spawn_serve();
    let observe_until = Instant::now() + Duration::from_secs(2);
    loop {
        assert!(
            Utc::now() < parked.not_before,
            "restart observation must remain before the persisted retry deadline"
        );
        fixture.assert_park_retained(&parked);
        fixture.assert_primary_override(&address, "after payment restart");
        assert_eq!(
            primary.requested_models().len() + fallback.requested_models().len(),
            2,
            "restart and ordinary reads must not dispatch before not_before"
        );
        assert_eq!(
            fixture.turn_count(),
            turns,
            "parking must happen before creating another model turn"
        );
        assert_eq!(
            fixture.recovery_snapshot(&source),
            snapshot,
            "restart must preserve root, owner, fences, grant, cursor, epoch and request ledger"
        );
        assert!(
            !json_contains(
                &json!(fixture.events(&address)),
                "canonical_provider_recovery_source_invalid"
            ),
            "normal payment exhaustion must not depend on the lineage safety limit"
        );
        if Instant::now() >= observe_until {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn auth_failure_chain_parks_within_budget_and_restart_preserves_deadline() {
    let _lock = server_lock();
    let primary = MockProvider::start(MockMode::Initialize, "primary-must-not-answer", false);
    let fallback = MockProvider::start(MockMode::Unauthorized, "fallback-must-not-answer", false);
    let mut env = primary_env(&primary);
    env.extend(fallback_env(&fallback));
    let mut fixture = Fixture::new(env);
    let (serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    primary.set_mode(MockMode::Unauthorized);
    let initial_turns = fixture.turn_count();
    let source = fixture.post_prompt(&address, "park the exhausted auth recovery");
    let deadline = Instant::now() + DEADLINE;
    let parked = loop {
        let dispatches = primary.requested_models().len() + fallback.requested_models().len();
        assert!(
            dispatches <= 3,
            "auth recovery must park within the existing epoch budget, not loop resolved episodes"
        );
        assert!(
            fixture.turn_count() - initial_turns <= 3,
            "exhausted candidates must not create empty model turns"
        );
        let paused = fixture.paused_events(&address);
        if let Some(parked) = fixture.parked_inputs().into_iter().find(|parked| {
            parked.not_before.signed_duration_since(Utc::now())
                >= chrono::Duration::from_std(PARK_WINDOW).unwrap()
                && paused.iter().any(|event| {
                    event["payload"]["message_id"] == parked.message_id
                        && event["payload"]["not_before"].as_str().is_some_and(|at| {
                            DateTime::parse_from_rfc3339(at).is_ok_and(|at| at == parked.not_before)
                        })
                })
        }) {
            break parked;
        }
        assert!(
            Instant::now() < deadline,
            "auth candidates never reached a committed park:\n{}",
            fixture.diagnostics(serve)
        );
        thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(primary.unauthorized_hits(), 1);
    assert_eq!(fallback.unauthorized_hits(), 1);
    assert_eq!(primary.requested_models(), ["gpt-5.4"]);
    assert_eq!(fallback.requested_models(), ["claude-sonnet-4-6"]);
    let snapshot = fixture.assert_auth_ledger(&source, 2);
    assert_eq!(parked.episode_key, snapshot["episode"]["key"]);
    assert_eq!(
        parked.chain_fingerprint,
        snapshot["episode"]["binding"]["chain_fingerprint"]
    );
    let turns = fixture.turn_count();
    assert!(turns - initial_turns <= 3);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(fixture.recovery_snapshot(&source), snapshot);

    fixture.kill(serve);
    let (_resumed, _address) = fixture.spawn_serve();
    let observe_until = Instant::now() + Duration::from_secs(2);
    loop {
        assert!(
            Utc::now() < parked.not_before,
            "restart observation must remain before the persisted retry deadline"
        );
        fixture.assert_park_retained(&parked);
        assert_eq!(
            primary.requested_models().len() + fallback.requested_models().len(),
            2,
            "restart and ordinary reads must not dispatch before not_before"
        );
        assert_eq!(
            fixture.turn_count(),
            turns,
            "parking must happen before creating another model turn"
        );
        assert_eq!(
            fixture.recovery_snapshot(&source),
            snapshot,
            "restart must preserve root, owner, fences, grant, cursor, epoch and request ledger"
        );
        if Instant::now() >= observe_until {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn cooldown_park_survives_sigkill_and_resumes_on_schedule_without_new_input() {
    let _lock = server_lock();
    let primary = MockProvider::start(MockMode::Initialize, "primary-recovered-final", false);
    let mut fixture = Fixture::new(primary_env(&primary));
    let (serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    fixture.post_prompt(&address, "recover after the restart");

    let parked = wait_for_parked_window(&fixture, &address, PARK_WINDOW, DEADLINE);
    let parked_until = parked.not_before;
    assert!(primary.rate_limited_hits() >= 1);

    // Crash the whole process group while the input is parked, then let every
    // future model request succeed before the replacement process starts.
    fixture.kill(serve);
    primary.set_mode(MockMode::Success);
    let (_resumed, address) = fixture.spawn_serve();
    let restarted_at = Utc::now();
    assert!(
        restarted_at < parked_until,
        "replacement daemon became healthy at {restarted_at} only after the parked deadline {parked_until}; \
         scheduled-recovery proof is void"
    );

    fixture.assert_park_retained(&parked);
    // No new message is submitted: recovery must be driven by the persisted
    // park deadline alone.
    let recovery_deadline = Instant::now() + DEADLINE;
    wait_for_brief_marker(&fixture, &address, "primary-recovered-final", DEADLINE);
    fixture.wait_input_completed_until(&parked.message_id, recovery_deadline);
    let final_dispatch_at = primary
        .last_success_at()
        .expect("recovered dispatch must reach the provider");
    assert!(
        final_dispatch_at + chrono::Duration::milliseconds(300) >= parked_until,
        "recovered dispatch happened before the persisted park deadline"
    );
    assert_eq!(
        primary.success_hits(),
        1,
        "recovery must dispatch exactly one successful model request"
    );
    fixture.wait_input_completed(&parked.message_id);
    fixture.assert_source_processed(&parked.message_id);
    let next = fixture.post_prompt(&address, "confirm the ordinary input queue remains live");
    fixture.wait_input_completed(&next);
    assert_eq!(primary.success_hits(), 2);
}

#[test]
fn cooling_primary_uses_healthy_fallback_and_never_parks() {
    let _lock = server_lock();
    let primary = MockProvider::start(MockMode::Initialize, "primary-recovered-final", false);
    let fallback = MockProvider::start(MockMode::Success, "fallback-recovered-final", false);
    let mut env = primary_env(&primary);
    env.extend(fallback_env(&fallback));
    let mut fixture = Fixture::new(env);
    let (_serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    fixture.post_prompt(&address, "use the fallback while the primary cools");

    wait_for_brief_marker(&fixture, &address, "fallback-recovered-final", DEADLINE);
    assert!(
        primary.rate_limited_hits() >= 1,
        "the primary must have been attempted and cooled down"
    );
    assert_eq!(
        primary.success_hits(),
        0,
        "the cooling primary must not serve the turn"
    );
    assert_eq!(
        fallback.success_hits(),
        1,
        "the healthy fallback must serve exactly one dispatch"
    );
    let paused = fixture.paused_events(&address);
    assert!(
        paused.is_empty(),
        "a healthy fallback must prevent parking: {paused:#?}"
    );
}

#[test]
fn unauthorized_primary_uses_healthy_fallback_and_never_parks() {
    let _lock = server_lock();
    let primary = MockProvider::start(MockMode::Initialize, "primary-must-not-answer", false);
    let fallback = MockProvider::start(MockMode::Success, "fallback-auth-recovered-final", false);
    let mut env = primary_env(&primary);
    env.extend(fallback_env(&fallback));
    let mut fixture = Fixture::new(env);
    let (_serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    primary.set_mode(MockMode::Unauthorized);
    fixture.post_prompt(
        &address,
        "use the fallback while the primary credential is invalid",
    );

    wait_for_brief_marker(
        &fixture,
        &address,
        "fallback-auth-recovered-final",
        DEADLINE,
    );
    assert_eq!(
        primary.unauthorized_hits(),
        1,
        "the invalid primary credential must be attempted exactly once"
    );
    assert_eq!(
        primary.success_hits(),
        0,
        "the unauthorized primary must not serve the turn"
    );
    assert_eq!(
        fallback.success_hits(),
        1,
        "the healthy fallback must serve exactly one dispatch"
    );
    let paused = fixture.paused_events(&address);
    assert!(
        paused.is_empty(),
        "a healthy fallback must prevent parking: {paused:#?}"
    );
}

#[test]
fn task_result_continuation_parked_in_cooldown_survives_restart_and_finishes_once() {
    let _lock = server_lock();
    let primary = MockProvider::start(MockMode::Initialize, "task-result-recovered-final", false);
    let mut fixture = Fixture::new(primary_env(&primary));
    let (serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    primary.arm_tool_call(fixture.path("completed-probe-count"));
    fixture.post_prompt(&address, "run the probe tool and then answer");

    // The first turn must complete with the one-shot tool call before any
    // cooldown park exists; the ExecCommand task result then re-enters the
    // model while the mock only offers 429.
    let tool_deadline = Instant::now() + DEADLINE;
    while primary.success_hits() < 1 {
        assert!(
            Instant::now() < tool_deadline,
            "tool-call turn never dispatched:\n{}",
            fixture.diagnostics(serve)
        );
        thread::sleep(Duration::from_millis(100));
    }

    let parked = wait_for_parked_window(&fixture, &address, PARK_WINDOW, DEADLINE);
    let parked_until = parked.not_before;
    let task_id = primary.task_id();
    let result_message_id = fixture.assert_task_source(&parked, &task_id);
    let original_settlement = fixture.task_settlement(&task_id);
    assert_eq!(original_settlement["message_id"], result_message_id);
    assert_eq!(
        fs::read_to_string(fixture.path("completed-probe-count")).unwrap(),
        "ran\n"
    );

    fixture.kill(serve);
    primary.set_mode(MockMode::Success);
    let (_resumed, address) = fixture.spawn_serve();
    let restarted_at = Utc::now();
    assert!(restarted_at < parked_until);
    fixture.assert_park_retained(&parked);
    assert_eq!(
        fixture.assert_task_source(&parked, &task_id),
        result_message_id
    );

    wait_for_brief_marker(&fixture, &address, "task-result-recovered-final", DEADLINE);
    fixture.wait_input_completed(&parked.message_id);
    let final_dispatch_at = primary
        .last_success_at()
        .expect("recovered continuation must reach the provider");
    assert!(final_dispatch_at + chrono::Duration::milliseconds(300) >= parked_until);
    assert_eq!(
        primary.success_hits(),
        3,
        "exactly the tool call, exact wait and one recovered continuation may succeed"
    );
    assert!(primary.rate_limited_hits() >= 1);
    fixture.assert_source_processed(&parked.message_id);
    fixture.assert_admitted_once(&result_message_id);
    fixture.assert_admitted_once(&parked.message_id);
    let settlement = fixture.task_settlement(&task_id);
    for key in [
        "result_identity",
        "message_id",
        "work_item_id",
        "rejoin_generation",
        "parent_turn_id",
    ] {
        assert_eq!(
            settlement[key], original_settlement[key],
            "task responsibility changed: {key}"
        );
    }
    assert_eq!(settlement["state"], "settled");
    assert_eq!(settlement["disposition"], "model_delivered");
    let next = fixture.post_prompt(&address, "confirm task recovery leaves the queue live");
    fixture.wait_input_completed(&next);
    assert_eq!(primary.success_hits(), 4);
    assert_eq!(
        fs::read_to_string(fixture.path("completed-probe-count")).unwrap(),
        "ran\n"
    );
}

fn start_context_case(
    case: ContextRecoveryCase,
    fallback: Option<&MockProvider>,
) -> (Fixture, MockProvider, usize, String) {
    let primary = MockProvider::start(MockMode::Initialize, "unused", false);
    let mut env = primary_env(&primary);
    if let Some(fallback) = fallback {
        env.extend(fallback_env(fallback));
    }
    env.push((
        "RUST_LOG".into(),
        "info,holon_runtime::runtime::turn::execution=debug".into(),
    ));
    let mut fixture = Fixture::new(env);
    fs::write(
        fixture.path("config.json"),
        json!({
            "models": {"catalog": {
                "openai/gpt-5.4": {"context_window_tokens": 131_072}
            }},
            "runtime": {"max_output_tokens": 4_096, "disable_provider_fallback": fallback.is_none()}
        })
        .to_string(),
    )
    .unwrap();
    let (serve, address) = fixture.spawn_serve();
    fixture.initialize_agent(&address, &primary);
    let counter = fixture.path("context-probe-count");
    primary.state.lock().unwrap().context_recovery = Some(ContextRecoveryMock {
        case,
        counter: counter.clone(),
        posts: Vec::new(),
    });
    (fixture, primary, serve, address)
}

fn round_audit_data(fixture: &Fixture, kind: &str, round: usize) -> Vec<Value> {
    let db = fixture.database();
    let mut query = db
        .prepare(
            "SELECT json_extract(data_json, '$.data') FROM audit_events
             WHERE agent_id = ?1 AND kind = ?2 AND
               coalesce(json_extract(data_json, '$.data.round'),
                        json_extract(data_json, '$.data.request_input_budget.round')) = ?3
             ORDER BY event_seq",
        )
        .unwrap();
    query
        .query_map(rusqlite::params![AGENT_ID, kind, round], |row| {
            row.get::<_, String>(0)
        })
        .unwrap()
        .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect()
}

fn assert_context_recovery_after_completed_tools(case: ContextRecoveryCase) {
    let _lock = server_lock();
    let fallback = matches!(case, ContextRecoveryCase::RetrySucceeds)
        .then(|| MockProvider::start(MockMode::Success, "unexpected fallback", false));
    let (fixture, primary, serve, address) = start_context_case(case, fallback.as_ref());
    let initial_turn_count = fixture.turn_count();
    let source = fixture.post_prompt(&address, "Run the three isolated probes and report back.");
    let stopped =
        "Turn stopped because the provider rejected the request with context_length_exceeded";
    let (terminal_kind, expected_brief, absent_brief) = match case {
        ContextRecoveryCase::RetrySucceeds => ("completed", CONTEXT_RECOVERED, stopped),
        ContextRecoveryCase::RetryRejected => ("aborted", stopped, CONTEXT_RECOVERED),
        ContextRecoveryCase::Calibration { .. } => unreachable!(),
    };
    fixture.wait_input_terminal_until(&source, terminal_kind, Instant::now() + DEADLINE);
    let briefs = fixture
        .try_get(&address, &format!("/api/agents/{AGENT_ID}/briefs?limit=64"))
        .unwrap();
    assert!(
        json_contains(&briefs, expected_brief),
        "missing {expected_brief}; brief kinds: {:?}; posts: {:?}",
        briefs
            .as_array()
            .unwrap()
            .iter()
            .map(|brief| &brief["kind"])
            .collect::<Vec<_>>(),
        primary
            .state
            .lock()
            .unwrap()
            .context_recovery
            .as_ref()
            .unwrap()
            .posts
    );
    fixture.assert_one_brief(&address, expected_brief);
    assert!(!json_contains(&briefs, absent_brief));
    if matches!(case, ContextRecoveryCase::RetryRejected) {
        assert!(
            json_contains(&briefs, "the single recovery request was also rejected"),
            "unexpected handoff: {briefs}; {}; posts: {:?}",
            fixture
                .diagnostics(serve)
                .lines()
                .filter(|line| line.contains("context recovery"))
                .collect::<Vec<_>>()
                .join("\n"),
            primary
                .state
                .lock()
                .unwrap()
                .context_recovery
                .as_ref()
                .unwrap()
                .posts
        );
        assert!(json_contains(&briefs, "3 recorded tool result(s)"));
        assert!(json_contains(&briefs, "The requested work is unfinished."));
    }
    assert_eq!(
        fixture.turn_count(),
        initial_turn_count + 1,
        "all probes, recovery and delivery belong to the same turn"
    );
    assert_eq!(
        fs::read_to_string(fixture.path("context-probe-count"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        CONTEXT_PROBE_CALLS,
        "no completed command may run again"
    );

    let state = primary.state.lock().unwrap();
    let posts = &state.context_recovery.as_ref().unwrap().posts;
    assert_eq!(
        posts.len(),
        CONTEXT_PROBE_CALLS.len() + 2,
        "expected the tool rounds, one rejected continuation and exactly one retry: {posts:?}"
    );
    assert!(
        posts
            .iter()
            .all(|post| post.path.ends_with("/responses") && post.stream != Some(true)),
        "expected only non-streaming Responses requests: {posts:?}"
    );
    let rejected = &posts[CONTEXT_PROBE_CALLS.len()];
    let retry = &posts[CONTEXT_PROBE_CALLS.len() + 1];
    assert_eq!(rejected.tool_calls, [true; CONTEXT_PROBE_CALLS.len()]);
    assert_eq!(rejected.tool_results, [true; CONTEXT_PROBE_CALLS.len()]);
    assert!(rejected.tail_result);
    assert!(
        retry.bytes < rejected.bytes,
        "retry must send a smaller HTTP body, not merely a smaller estimate: {posts:?}"
    );
    assert!(
        retry.tool_calls[CONTEXT_PROBE_CALLS.len() - 1] && retry.tail_result,
        "retry must retain the latest necessary call and its visible result: {retry:?}"
    );
    drop(state);

    let round = CONTEXT_PROBE_CALLS.len() + 1;
    if let Some(fallback) = fallback.as_ref() {
        assert_eq!(fallback.success_hits(), 0, "fallback was never dispatched");
    }
    let finished = round_audit_data(&fixture, "provider_request_finished", round);
    let budgets = finished
        .iter()
        .map(|event| {
            let budget = &event["request_input_budget"];
            assert_eq!(budget["request_id"], event["request_id"]);
            budget
        })
        .collect::<Vec<_>>();
    let [failed, retried] = budgets.as_slice() else {
        panic!("expected one budget diagnostic per attempted request: {budgets:?}");
    };
    assert_ne!(failed["request_id"], retried["request_id"]);
    assert!(failed["actual_input_tokens"].is_null());
    match case {
        ContextRecoveryCase::RetrySucceeds => assert_eq!(retried["actual_input_tokens"], 3),
        ContextRecoveryCase::RetryRejected => assert!(retried["actual_input_tokens"].is_null()),
        ContextRecoveryCase::Calibration { .. } => unreachable!(),
    }
    for budget in &budgets {
        assert!(budget["request_id"].is_string());
        assert!(budget["projection_estimated_input_tokens"].is_u64());
        assert!(budget["send_estimated_input_tokens"].is_u64());
        assert!(budget["calibration_source"].is_string());
        assert_eq!(budget["requested_output_tokens"], 4_096);
        assert!(budget["effective_output_tokens"].as_u64().unwrap() > 0);
        assert!(!json_contains(budget, CONTEXT_TAIL_RESULT));
    }
    assert!(
        retried["send_estimated_input_tokens"].as_u64().unwrap()
            < failed["send_estimated_input_tokens"].as_u64().unwrap()
    );
}

#[test]
fn context_recovery_after_completed_tools_retries_smaller_and_finishes_same_turn() {
    assert_context_recovery_after_completed_tools(ContextRecoveryCase::RetrySucceeds);
}

#[test]
fn context_recovery_after_completed_tools_second_rejection_hands_off_same_turn() {
    assert_context_recovery_after_completed_tools(ContextRecoveryCase::RetryRejected);
}

#[test]
fn context_calibration_crosses_the_soft_line_and_sends_a_smaller_request() {
    let _lock = server_lock();
    let run = |reported_input_tokens| {
        let (fixture, primary, _, address) = start_context_case(
            ContextRecoveryCase::Calibration {
                reported_input_tokens,
            },
            None,
        );
        let source =
            fixture.post_prompt(&address, "Run the three isolated probes and report back.");
        fixture.wait_input_completed(&source);
        fixture.assert_one_brief(&address, CONTEXT_RECOVERED);

        let compactions = round_audit_data(
            &fixture,
            "turn_local_compaction_applied",
            CONTEXT_PROBE_CALLS.len() + 1,
        );
        let state = primary.state.lock().unwrap();
        let posts = &state.context_recovery.as_ref().unwrap().posts;
        let next = &posts[CONTEXT_PROBE_CALLS.len()];
        assert!(next.tool_calls[CONTEXT_PROBE_CALLS.len() - 1] && next.tail_result);
        (next.bytes, compactions)
    };

    let (control_bytes, control_compactions) = run(5);
    let (calibrated_bytes, compactions) = run(115_000);
    assert!(control_compactions.is_empty());
    assert_eq!(compactions.len(), 1);
    assert_eq!(
        compactions[0]["trigger_reason"],
        "estimated_tokens_exceeded_trigger"
    );
    assert!(calibrated_bytes < control_bytes);
}
