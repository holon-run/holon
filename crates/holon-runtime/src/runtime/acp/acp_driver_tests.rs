use super::*;
use holon_acp::protocol::{ContentBlock, PlanEntry, UsageCost};
use holon_acp::PermissionOption;

fn execution(root: &std::path::Path, writable: bool) -> EffectiveExecution {
    let access = if writable {
        crate::system::WorkspaceAccessMode::ExclusiveWrite
    } else {
        crate::system::WorkspaceAccessMode::SharedRead
    };
    let view = crate::system::WorkspaceView::new(
        Some("ws-acp".into()),
        root.to_path_buf(),
        root.to_path_buf(),
        root.to_path_buf(),
        None,
        Some(access),
        crate::system::WorkspaceProjectionKind::CanonicalRoot,
        None,
    )
    .expect("workspace view");
    EffectiveExecution {
        profile: crate::system::ExecutionProfile::default(),
        workspace: view,
        scope: crate::system::ExecutionScopeKind::AgentTurn,
        attached_workspaces: Vec::new(),
    }
}

fn unattended_gate(execution: &EffectiveExecution) -> AcpPermissionGate {
    AcpPermissionGate::new(execution, AcpPermissionMode::Unattended, None)
}

#[test]
fn projects_thought_tool_and_read_only_session_updates() {
    // case=mixed_blocks_and_evidence
    let projection = project_updates(&[
        SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::text("planning"),
        },
        SessionUpdate::AgentMessageChunk {
            content: ContentBlock::text("done"),
        },
        SessionUpdate::ToolCall {
            tool_call: ToolCall {
                tool_call_id: "call-1".into(),
                kind: Some("read".into()),
                raw_input: Some(json!({"path": "src/lib.rs"})),
                ..ToolCall::default()
            },
        },
        SessionUpdate::UsageUpdate {
            used: 12,
            size: 100,
            cost: Some(UsageCost {
                amount: 0.01,
                currency: "USD".into(),
            }),
        },
        SessionUpdate::Plan {
            entries: vec![PlanEntry::default()],
        },
    ]);
    assert_eq!(projection.text, "done", "case=mixed_blocks_and_evidence");
    assert!(
        matches!(projection.blocks[0], ModelBlock::ReasoningText { .. }),
        "case=mixed_blocks_and_evidence"
    );
    assert!(
        matches!(projection.blocks[1], ModelBlock::Text { .. }),
        "case=mixed_blocks_and_evidence"
    );
    assert!(
        matches!(projection.blocks[2], ModelBlock::ProviderToolUse { .. }),
        "case=mixed_blocks_and_evidence"
    );
    let usage = projection.usage.expect("case=mixed_blocks_and_evidence");
    assert_eq!(
        usage["scope"], "acp_session_context_window",
        "case=mixed_blocks_and_evidence"
    );
    assert_eq!(usage["used"], 12, "case=mixed_blocks_and_evidence");
    assert!(
        projection
            .evidence
            .iter()
            .any(|item| item["kind"] == "plan"),
        "case=mixed_blocks_and_evidence"
    );

    // case=read_only_updates_produce_no_model_blocks
    let read_only = project_updates(&[
        SessionUpdate::Plan {
            entries: vec![PlanEntry {
                content: "step one".into(),
                priority: None,
                status: Some("pending".into()),
            }],
        },
        SessionUpdate::SubagentUpdate {
            session_id: "sub-1".into(),
            title: Some("child".into()),
            description: None,
            state: Some(json!("running")),
        },
        SessionUpdate::UsageUpdate {
            used: 10,
            size: 100,
            cost: None,
        },
    ]);
    assert!(
        read_only.blocks.is_empty(),
        "case=read_only_updates_produce_no_model_blocks: plan/subagent/usage updates never create model blocks"
    );
    let plan = read_only
        .evidence
        .iter()
        .find(|entry| entry["kind"] == "plan")
        .expect("case=read_only_updates_produce_no_model_blocks: plan evidence");
    assert_eq!(
        plan["entries"][0]["content"], "step one",
        "case=read_only_updates_produce_no_model_blocks"
    );
    let subagent = read_only
        .evidence
        .iter()
        .find(|entry| entry["kind"] == "subagents")
        .expect("case=read_only_updates_produce_no_model_blocks: subagent evidence");
    assert_eq!(
        subagent["session_update"], "subagent_update",
        "case=read_only_updates_produce_no_model_blocks"
    );
    assert_eq!(
        subagent["update"]["sessionId"], "sub-1",
        "case=read_only_updates_produce_no_model_blocks"
    );
    let usage = read_only
        .usage
        .as_ref()
        .expect("case=read_only_updates_produce_no_model_blocks: usage projection");
    assert_eq!(
        usage["used"], 10,
        "case=read_only_updates_produce_no_model_blocks"
    );
    assert_eq!(
        usage["size"], 100,
        "case=read_only_updates_produce_no_model_blocks"
    );
}

#[tokio::test]
async fn permission_gate_rejects_paths_outside_the_bound_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = unattended_gate(&execution(dir.path(), true));
    let outside = gate
        .decide(&PermissionRequest {
            session_id: "s".into(),
            tool_call: json!({
                "toolCallId": "call-1",
                "kind": "read",
                "rawInput": {"path": "/etc/passwd"}
            }),
            options: vec![
                PermissionOption {
                    option_id: "allow_once".into(),
                    name: "Allow once".into(),
                    kind: None,
                },
                PermissionOption {
                    option_id: "reject_once".into(),
                    name: "Reject".into(),
                    kind: None,
                },
            ],
        })
        .await;
    assert!(
        matches!(outside, PermissionOutcome::Selected { option_id } if option_id == "reject_once")
    );
    assert_eq!(
        gate.recorded()[0]["reason"],
        "path_outside_bound_execution_root"
    );

    let traversal = format!("{}/../etc/passwd", dir.path().display());
    let rejected_traversal = gate
        .decide(&PermissionRequest {
            session_id: "s".into(),
            tool_call: json!({
                "toolCallId": "call-traversal",
                "kind": "read",
                "rawInput": {"path": traversal}
            }),
            options: vec![PermissionOption {
                option_id: "reject_once".into(),
                name: "Reject".into(),
                kind: None,
            }],
        })
        .await;
    assert!(
        matches!(rejected_traversal, PermissionOutcome::Selected { option_id } if option_id == "reject_once")
    );
    assert_eq!(
        gate.recorded()[1]["reason"],
        "path_outside_bound_execution_root"
    );

    let inside = dir.path().join("src/lib.rs");
    let allowed = gate
        .decide(&PermissionRequest {
            session_id: "s".into(),
            tool_call: json!({
                "toolCallId": "call-2",
                "kind": "read",
                "rawInput": {"path": inside}
            }),
            options: vec![PermissionOption {
                option_id: "allow_once".into(),
                name: "Allow once".into(),
                kind: None,
            }],
        })
        .await;
    assert!(
        matches!(allowed, PermissionOutcome::Selected { option_id } if option_id == "allow_once")
    );
}

#[tokio::test]
async fn read_only_scope_rejects_write_kinds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = unattended_gate(&execution(dir.path(), false));
    let outcome = gate
        .decide(&PermissionRequest {
            session_id: "s".into(),
            tool_call: json!({"toolCallId": "call-3", "kind": "edit"}),
            options: vec![PermissionOption {
                option_id: "reject_once".into(),
                name: "Reject".into(),
                kind: None,
            }],
        })
        .await;
    assert!(matches!(
        outcome,
        PermissionOutcome::Selected { .. } | PermissionOutcome::Cancelled
    ));
    assert_eq!(gate.recorded()[0]["reason"], "bound_workspace_is_read_only");
}

#[test]
fn permission_gate_does_not_treat_persistent_allow_as_allow_once() {
    let request = PermissionRequest {
        session_id: "s".into(),
        tool_call: json!({"toolCallId": "call-4", "kind": "read"}),
        options: vec![
            PermissionOption {
                option_id: "allow_session".into(),
                name: "Allow for session".into(),
                kind: None,
            },
            PermissionOption {
                option_id: "reject_once".into(),
                name: "Reject".into(),
                kind: None,
            },
        ],
    };
    assert_eq!(allow_once_option(&request), None);
}

#[test]
fn resume_binding_matches_exact_profile_root_and_dirs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exec = execution(dir.path(), true);
    let (root, exec_dirs) = execution_binding(&exec, HarnessPolicy::LegacyFlags);
    assert_eq!(root, dir.path().to_string_lossy(), "case=execution_binding");
    assert!(
        binding_matches(
            "antigravity",
            &root,
            &exec_dirs,
            "antigravity",
            &root,
            &exec_dirs
        ),
        "case=execution_binding"
    );

    let dirs = vec!["/srv/shared".to_string()];
    for (case, other_profile, other_root, other_dirs, expected) in [
        ("exact_match", "agy", "/root", dirs.as_slice(), true),
        (
            "different_profile",
            "other",
            "/root",
            dirs.as_slice(),
            false,
        ),
        ("different_root", "agy", "/root2", dirs.as_slice(), false),
        ("different_dirs", "agy", "/root", &[][..], false),
    ] {
        assert_eq!(
            binding_matches("agy", "/root", &dirs, other_profile, other_root, other_dirs),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn recovery_handoff_only_injects_a_summary_when_one_is_available() {
    assert_eq!(
        recovery_handoff_prompt("next step", Some("planner"), None, None),
        handoff_prompt("next step", Some("planner"))
    );
    assert_eq!(
        recovery_handoff_prompt("next step", None, None, Some("")),
        handoff_prompt("next step", None)
    );
    let with_summary = recovery_handoff_prompt("next step", None, None, Some("last words"));
    assert!(
        with_summary.starts_with("Bounded handoff from the previous ACP session:\nlast words\n\n")
    );
    assert!(with_summary.ends_with(&handoff_prompt("next step", None)));

    let rotation = AcpSessionRotation {
        previous_session_id: "sess-old".into(),
        reason: "binding_mismatch",
    };
    let rotated_without_summary = recovery_handoff_prompt("next step", None, Some(&rotation), None);
    assert!(rotated_without_summary.contains("sess-old"));
    assert!(rotated_without_summary.contains("binding_mismatch"));
    assert!(rotated_without_summary.contains("holon transcript --limit 20"));
    assert!(rotated_without_summary.ends_with(&handoff_prompt("next step", None)));
}

#[test]
fn acp_session_state_decodes_legacy_payload_without_optional_fields() {
    // Older state payloads predate the additional-directory and model fields.
    let legacy = serde_json::json!({
        "acp_profile": "antigravity",
        "resume_session_id": "sess-1",
        "bound_execution_root": "/root",
    });
    let decoded_legacy: crate::types::AcpSessionState =
        serde_json::from_value(legacy).expect("decode legacy");
    assert!(decoded_legacy.bound_additional_dirs.is_empty());
    assert_eq!(decoded_legacy.current_model, None);
}

// --- Continuity: hot reuse, idle retirement, and degraded rotation. ---

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use holon_acp::jsonrpc::Frame;
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

mod access_matrix_tests;
mod agents_md_reminder_tests;
mod authenticate_tests;
#[cfg(unix)]
mod builtin_profile_tests;
mod continuity_tests;
mod model_tests;

use crate::context::ContextConfig;
use crate::provider::StubProvider;
use crate::runtime::RuntimeHandle;
use crate::system::process::ProcessOutput;
use crate::system::RunningProcessExitStatus;

/// How the mock peer answers session continuation calls.
#[derive(Clone, Default)]
struct TestPeerConfig {
    supports_resume: bool,
    supports_load: bool,
    resume_missing: bool,
    /// Error response for `session/prompt`, used to exercise ACP failure paths.
    prompt_error: Option<holon_acp::RpcError>,
    model_behavior: TestPeerModelBehavior,
}

#[derive(Clone, Copy, Default)]
enum TestPeerModelBehavior {
    #[default]
    Unsupported,
    AcceptMeta,
    Legacy,
    ModelTimeout,
    Modern,
    ModernWithThinking,
}

impl TestPeerModelBehavior {
    fn modern_with_thinking_options(model: &str, thinking: Option<&str>) -> Value {
        let model_opt = json!({
            "category": "model",
            "type": "select",
            "id": "model",
            "currentValue": model,
            "options": [
                {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                {"value": "gemini-4-carbon", "name": "Gemini 4 Carbon"},
                {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
                {"value": "gemini-pro-orchestrator", "name": "Orchestrator"}
            ]
        });
        match model {
            "gemini-pro-orchestrator" => json!([model_opt]),
            "claude-opus-5-5" => json!([
                model_opt,
                {
                    "category": "thought_level",
                    "type": "select",
                    "id": "thought_level",
                    "name": "Thinking Level",
                    "currentValue": thinking.unwrap_or("high"),
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "medium", "name": "Medium"},
                        {"value": "high", "name": "High"}
                    ]
                }
            ]),
            _ => json!([
                model_opt,
                {
                    "category": "thought_level",
                    "type": "select",
                    "id": "thought_level",
                    "name": "Thinking Level",
                    "currentValue": thinking.unwrap_or("high"),
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "medium", "name": "Medium"},
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                }
            ]),
        }
    }

    fn session_info(self, session_id: &str, params: &Option<Value>) -> Value {
        let mut response = json!({ "sessionId": session_id });
        match self {
            Self::Unsupported => {}
            Self::AcceptMeta | Self::Legacy | Self::ModelTimeout => {
                let model = if matches!(self, Self::AcceptMeta) {
                    params
                        .as_ref()
                        .and_then(|params| params.pointer("/_meta/model"))
                        .and_then(Value::as_str)
                        .unwrap_or("harness-default")
                } else {
                    "harness-default"
                };
                response["models"] = json!({"currentModelId": model});
            }
            Self::Modern => {
                response["configOptions"] = json!([{
                    "category": "model", "type": "select", "id": "test-model-option",
                    "currentValue": "harness-default",
                    "options": [
                        {"value": "harness-default", "name": "Harness default"},
                        {"value": "selected-model", "name": "Selected model"}
                    ]
                }]);
            }
            Self::ModernWithThinking => {
                response["configOptions"] =
                    Self::modern_with_thinking_options("gemini-4-neon", Some("high"));
            }
        }
        response
    }
}

/// Session ids are unique per mock connection so a rotated session is
/// distinguishable from the retired one, matching real peers.
static TEST_PEER_SESSION_SEQ: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
struct TestPeerLogState {
    handshakes: usize,
    methods: Vec<String>,
    requests: Vec<(String, Option<Value>)>,
    prompts: Vec<(String, String)>,
    prompt_blocks: Vec<Vec<Value>>,
    new_sessions: Vec<String>,
    new_session_system_prompts: Vec<Option<String>>,
    resumed_sessions: Vec<String>,
    session_meta: Vec<(String, Value)>,
    config_option_calls: Vec<(String, String)>,
    spawn_envs: Vec<std::collections::BTreeMap<String, String>>,
}

/// What the mock peer observed across every connection it served.
#[derive(Default)]
struct TestPeerLog {
    state: std::sync::Mutex<TestPeerLogState>,
    model_attempt_started: tokio::sync::Notify,
    release_model_attempt: tokio::sync::Notify,
}

impl TestPeerLog {
    fn handshakes(&self) -> usize {
        self.state.lock().unwrap().handshakes
    }

    fn method_count(&self, method: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .methods
            .iter()
            .filter(|seen| *seen == method)
            .count()
    }

    fn methods(&self) -> Vec<String> {
        self.state.lock().unwrap().methods.clone()
    }

    fn requests(&self) -> Vec<(String, Option<Value>)> {
        self.state.lock().unwrap().requests.clone()
    }

    fn prompts(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().prompts.clone()
    }

    fn prompt_blocks(&self) -> Vec<Vec<Value>> {
        self.state.lock().unwrap().prompt_blocks.clone()
    }

    fn new_sessions(&self) -> Vec<String> {
        self.state.lock().unwrap().new_sessions.clone()
    }

    fn resumed_sessions(&self) -> Vec<String> {
        self.state.lock().unwrap().resumed_sessions.clone()
    }

    fn spawn_envs(&self) -> Vec<std::collections::BTreeMap<String, String>> {
        self.state.lock().unwrap().spawn_envs.clone()
    }

    fn session_meta(&self) -> Vec<(String, Value)> {
        self.state.lock().unwrap().session_meta.clone()
    }

    fn config_option_calls(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().config_option_calls.clone()
    }

    fn new_session_system_prompts(&self) -> Vec<Option<String>> {
        self.state
            .lock()
            .unwrap()
            .new_session_system_prompts
            .clone()
    }
}

/// The process-group proof a test harness hands to the reaper.
#[derive(Default)]
struct TestProcessGroup {
    empty: AtomicBool,
    graceful_stops: AtomicUsize,
}

impl RegisteredProcessGroupProbe for TestProcessGroup {
    fn observe(&self) -> RegisteredProcessGroupQuiescence {
        if self.empty.load(Ordering::SeqCst) {
            RegisteredProcessGroupQuiescence::Empty
        } else {
            RegisteredProcessGroupQuiescence::NonEmpty
        }
    }
}

/// Stand-in for the spawned `agy acp` process.
struct TestHarnessProcess {
    group: Arc<TestProcessGroup>,
    /// Simulates a resident harness that exited on its own.
    exited: bool,
}

#[async_trait::async_trait]
impl RunningProcess for TestHarnessProcess {
    fn id(&self) -> String {
        "test-acp-harness".into()
    }

    fn take_stdout(&mut self) -> Option<Box<dyn ProcessOutput>> {
        None
    }

    fn take_stderr(&mut self) -> Option<Box<dyn ProcessOutput>> {
        None
    }

    async fn write_stdin(&mut self, _data: &[u8]) -> Result<()> {
        Ok(())
    }

    async fn wait(&mut self) -> Result<RunningProcessExitStatus> {
        Ok(RunningProcessExitStatus::new(Some(0), None))
    }

    async fn try_status(&mut self) -> Result<Option<RunningProcessExitStatus>> {
        Ok(self
            .exited
            .then(|| RunningProcessExitStatus::new(Some(0), None)))
    }

    async fn stop(&mut self, signal: StopSignal) -> Result<()> {
        if signal == StopSignal::Graceful {
            self.group.graceful_stops.fetch_add(1, Ordering::SeqCst);
        }
        self.group.empty.store(true, Ordering::SeqCst);
        Ok(())
    }
}

fn acp_continuity_runtime() -> (tempfile::TempDir, tempfile::TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    (home, workspace, runtime)
}

async fn install_test_peer(runtime: &RuntimeHandle, config: TestPeerConfig) -> Arc<TestPeerLog> {
    install_test_peer_with(runtime, config, 0).await
}

/// Install a mock peer whose first `exited_processes` harness spawns report
/// a dead process, simulating a resident harness that exited on its own.
async fn install_test_peer_with(
    runtime: &RuntimeHandle,
    config: TestPeerConfig,
    exited_processes: usize,
) -> Arc<TestPeerLog> {
    install_test_peer_with_gates(runtime, config, exited_processes, None).await
}

#[derive(Default)]
struct TestPromptGates {
    finish_tool: tokio::sync::Notify,
    finish_prompt: tokio::sync::Notify,
}

async fn install_test_peer_with_gates(
    runtime: &RuntimeHandle,
    config: TestPeerConfig,
    exited_processes: usize,
    gates: Option<Arc<TestPromptGates>>,
) -> Arc<TestPeerLog> {
    install_test_peer_full(runtime, config, exited_processes, gates, None, false).await
}

async fn install_test_peer_with_system_prompt(
    runtime: &RuntimeHandle,
    config: TestPeerConfig,
    system_prompt_capability: Option<Value>,
) -> Arc<TestPeerLog> {
    install_test_peer_full(runtime, config, 0, None, system_prompt_capability, false).await
}

async fn install_test_peer_with_image_cap(
    runtime: &RuntimeHandle,
    config: TestPeerConfig,
    exited_processes: usize,
    gates: Option<Arc<TestPromptGates>>,
    prompt_image_cap: bool,
) -> Arc<TestPeerLog> {
    install_test_peer_full(
        runtime,
        config,
        exited_processes,
        gates,
        None,
        prompt_image_cap,
    )
    .await
}

async fn install_test_peer_full(
    runtime: &RuntimeHandle,
    config: TestPeerConfig,
    exited_processes: usize,
    gates: Option<Arc<TestPromptGates>>,
    system_prompt_capability: Option<Value>,
    prompt_image_cap: bool,
) -> Arc<TestPeerLog> {
    let log = Arc::new(TestPeerLog::default());
    let factory_log = Arc::clone(&log);
    let config = Arc::new(config);
    let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    runtime
        .install_acp_test_harness(Arc::new(move |handler, env| {
            factory_log
                .state
                .lock()
                .unwrap()
                .spawn_envs
                .push(env.into_iter().collect());
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            tokio::spawn(run_test_peer(
                server_io,
                Arc::clone(&config),
                Arc::clone(&factory_log),
                gates.clone(),
                system_prompt_capability.clone(),
                prompt_image_cap,
            ));
            let client = AcpClient::new(client_io, handler);
            let client = if matches!(config.model_behavior, TestPeerModelBehavior::ModelTimeout) {
                client.with_request_timeout(Duration::from_secs(1))
            } else {
                client
            };
            let client = Arc::new(client);
            let group = Arc::new(TestProcessGroup::default());
            let spawn_index = spawns.fetch_add(1, Ordering::SeqCst);
            let process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>> =
                Arc::new(tokio::sync::Mutex::new(Box::new(TestHarnessProcess {
                    group: Arc::clone(&group),
                    exited: spawn_index < exited_processes,
                })));
            AcpTestHarness {
                client,
                process,
                group: Some(group),
            }
        }))
        .await;
    log
}

async fn write_peer_frame(writer: &mut (impl AsyncWriteExt + Unpin), frame: Frame) {
    let mut line = frame.to_line().expect("frame line");
    line.push('\n');
    writer.write_all(line.as_bytes()).await.unwrap();
    writer.flush().await.unwrap();
}

fn param_session_id(params: &Option<Value>) -> String {
    params
        .as_ref()
        .and_then(|params| params.get("sessionId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn prompt_text(params: &Option<Value>) -> String {
    params
        .as_ref()
        .and_then(|params| params.get("prompt"))
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

async fn run_test_peer(
    stream: tokio::io::DuplexStream,
    config: Arc<TestPeerConfig>,
    log: Arc<TestPeerLog>,
    gates: Option<Arc<TestPromptGates>>,
    system_prompt_capability: Option<Value>,
    prompt_image_cap: bool,
) {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut lines = BufReader::new(read_half).lines();
    while let Some(line) = lines.next_line().await.expect("mock peer read") {
        if line.trim().is_empty() {
            continue;
        }
        let frame = Frame::parse(&line).expect("mock peer frame");
        let Frame::Request { id, method, params } = frame else {
            continue;
        };
        {
            let mut state = log.state.lock().unwrap();
            state.methods.push(method.clone());
            state.requests.push((method.clone(), params.clone()));
            if matches!(
                method.as_str(),
                "session/new" | "session/load" | "session/resume"
            ) {
                state.session_meta.push((
                    method.clone(),
                    params
                        .as_ref()
                        .and_then(|value| value.get("_meta"))
                        .cloned()
                        .unwrap_or_default(),
                ));
            }
        }
        match method.as_str() {
            "initialize" => {
                log.state.lock().unwrap().handshakes += 1;
                let mut session_caps = if config.supports_resume {
                    json!({ "resume": {} })
                } else {
                    json!({})
                };
                if let Some(system_prompt) = &system_prompt_capability {
                    session_caps["systemPrompt"] = system_prompt.clone();
                }
                let capabilities = json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": config.supports_load,
                        "promptCapabilities": {
                            "image": prompt_image_cap,
                        },
                        "sessionCapabilities": session_caps,
                    },
                    "authMethods": [],
                });
                write_peer_frame(
                    &mut write_half,
                    Frame::Response {
                        id,
                        result: capabilities,
                    },
                )
                .await;
            }
            "session/new" => {
                let system_prompt = params
                    .as_ref()
                    .and_then(|value| value.get("systemPrompt"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let session_id = {
                    let mut state = log.state.lock().unwrap();
                    let next = TEST_PEER_SESSION_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
                    let session_id = format!("s{next}");
                    state.new_sessions.push(session_id.clone());
                    state.new_session_system_prompts.push(system_prompt);
                    session_id
                };
                write_peer_frame(
                    &mut write_half,
                    Frame::Response {
                        id,
                        result: config.model_behavior.session_info(&session_id, &params),
                    },
                )
                .await;
            }
            "session/resume" => {
                let requested = param_session_id(&params);
                log.state
                    .lock()
                    .unwrap()
                    .resumed_sessions
                    .push(requested.clone());
                let reply = if config.resume_missing {
                    Frame::Error {
                        id,
                        error: holon_acp::RpcError {
                            code: -32002,
                            message: "session not found".into(),
                            data: None,
                        },
                    }
                } else {
                    Frame::Response {
                        id,
                        result: if matches!(config.model_behavior, TestPeerModelBehavior::Legacy) {
                            json!({})
                        } else {
                            config.model_behavior.session_info(&requested, &params)
                        },
                    }
                };
                write_peer_frame(&mut write_half, reply).await;
            }
            "session/load" => {
                let requested = param_session_id(&params);
                log.state
                    .lock()
                    .unwrap()
                    .resumed_sessions
                    .push(requested.clone());
                // Replay history the client must drain without re-writing
                // it to the Holon ledger.
                write_peer_frame(
                    &mut write_half,
                    Frame::Notification {
                        method: "session/update".into(),
                        params: Some(json!({
                            "sessionId": requested,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": "replayed" },
                            },
                        })),
                    },
                )
                .await;
                write_peer_frame(
                    &mut write_half,
                    Frame::Response {
                        id,
                        result: if matches!(config.model_behavior, TestPeerModelBehavior::Legacy) {
                            Value::Null
                        } else {
                            config.model_behavior.session_info(&requested, &params)
                        },
                    },
                )
                .await;
            }
            "session/set_model"
                if matches!(config.model_behavior, TestPeerModelBehavior::Legacy) =>
            {
                assert!(!param_session_id(&params).is_empty());
                let model = params.as_ref().and_then(|params| params.get("modelId"));
                let response = match model.and_then(Value::as_str) {
                    Some("paused-model") => {
                        log.model_attempt_started.notify_one();
                        log.release_model_attempt.notified().await;
                        Frame::Response {
                            id,
                            result: json!({"currentModelId": "paused-model"}),
                        }
                    }
                    Some("selected-model" | "reloaded-model") => Frame::Response {
                        id,
                        result: json!({}),
                    },
                    _ => Frame::Error {
                        id,
                        error: holon_acp::RpcError::new(-32602, "unknown model; run agy models"),
                    },
                };
                write_peer_frame(&mut write_half, response).await;
            }
            "session/set_model"
                if matches!(config.model_behavior, TestPeerModelBehavior::ModelTimeout) =>
            {
                // Keep the connection alive without replying to this request.
            }
            "session/set_config_option"
                if matches!(
                    config.model_behavior,
                    TestPeerModelBehavior::Modern | TestPeerModelBehavior::ModernWithThinking
                ) =>
            {
                assert!(!param_session_id(&params).is_empty());
                let params = params.unwrap();
                let config_id = params["configId"].as_str().unwrap_or("").to_owned();
                let value = params["value"].as_str().unwrap_or("").to_owned();
                log.state
                    .lock()
                    .unwrap()
                    .config_option_calls
                    .push((config_id.clone(), value.clone()));
                if matches!(
                    config.model_behavior,
                    TestPeerModelBehavior::ModernWithThinking
                ) {
                    let (next_model, next_thinking) = {
                        let mut state = log.state.lock().unwrap();
                        // Track the peer's active model/thinking pair in spawn_envs
                        // sentinel or derive from prior config_option_calls.
                        let mut current_model = "gemini-4-neon".to_string();
                        let mut current_thinking = "high".to_string();
                        for (cid, val) in &state.config_option_calls {
                            if cid == "model"
                                && matches!(
                                    val.as_str(),
                                    "gemini-4-neon"
                                        | "gemini-4-carbon"
                                        | "claude-opus-5-5"
                                        | "gemini-pro-orchestrator"
                                )
                            {
                                current_model = val.clone();
                                if current_model == "gemini-4-carbon" {
                                    current_thinking = "medium".to_string();
                                }
                                if current_model == "claude-opus-5-5" && current_thinking == "xhigh"
                                {
                                    current_thinking = "high".to_string();
                                }
                            } else if cid == "thought_level" {
                                let allowed: &[&str] = match current_model.as_str() {
                                    "gemini-pro-orchestrator" => &[],
                                    "claude-opus-5-5" => &["low", "medium", "high"],
                                    _ => &["low", "medium", "high", "xhigh"],
                                };
                                if allowed.contains(&val.as_str()) {
                                    current_thinking = val.clone();
                                }
                            }
                        }
                        let _ = &mut state;
                        (current_model, current_thinking)
                    };
                    let options = TestPeerModelBehavior::modern_with_thinking_options(
                        &next_model,
                        Some(&next_thinking),
                    );
                    write_peer_frame(
                        &mut write_half,
                        Frame::Response {
                            id,
                            result: json!({"configOptions": options}),
                        },
                    )
                    .await;
                    continue;
                }
                assert_eq!(config_id, "test-model-option");
                let mut option = json!({
                    "type": "select", "id": "test-model-option",
                    "options": [
                        {"value": "harness-default", "name": "Harness default"},
                        {"value": "selected-model", "name": "Selected model"}
                    ]
                });
                match value.as_str() {
                    "selected-model" => option["currentValue"] = json!("selected-model"),
                    "mismatch-model" => option["currentValue"] = json!("harness-default"),
                    "no-echo-model" => {}
                    other => panic!("unexpected model fixture: {other:?}"),
                }
                write_peer_frame(
                    &mut write_half,
                    Frame::Response {
                        id,
                        result: json!({"configOptions": [option]}),
                    },
                )
                .await;
            }
            "session/prompt" => {
                let session_id = param_session_id(&params);
                let text = prompt_text(&params);
                let blocks = params
                    .as_ref()
                    .and_then(|value| value.get("prompt"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let round = {
                    let mut state = log.state.lock().unwrap();
                    state.prompts.push((session_id.clone(), text));
                    state.prompt_blocks.push(blocks);
                    state.prompts.len()
                };
                if let Some(error) = config.prompt_error.clone() {
                    write_peer_frame(&mut write_half, Frame::Error { id, error }).await;
                    continue;
                }
                write_peer_frame(
                    &mut write_half,
                    Frame::Notification {
                        method: "session/update".into(),
                        params: Some(json!({
                            "sessionId": session_id,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {
                                    "type": "text",
                                    "text": format!("round {round}"),
                                },
                            },
                        })),
                    },
                )
                .await;
                if let Some(gates) = &gates {
                    for update in [
                        json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "content": {"type": "text", "text": "PRIVATE_THOUGHT"},
                        }),
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "PRIVATE_CALL_ID",
                            "title": "PRIVATE_TITLE",
                            "kind": "execute",
                            "status": "in_progress",
                            "rawInput": {"secret": "PRIVATE_INPUT"},
                        }),
                        json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": "PRIVATE_CALL_ID",
                            "status": "completed",
                            "rawOutput": {"secret": "PRIVATE_OUTPUT"},
                        }),
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": " finished."},
                        }),
                    ] {
                        match update["sessionUpdate"].as_str() {
                            Some("tool_call_update") => gates.finish_tool.notified().await,
                            Some("agent_message_chunk") => gates.finish_prompt.notified().await,
                            _ => {}
                        }
                        write_peer_frame(
                            &mut write_half,
                            Frame::Notification {
                                method: "session/update".into(),
                                params: Some(json!({
                                    "sessionId": session_id,
                                    "update": update,
                                })),
                            },
                        )
                        .await;
                    }
                }
                write_peer_frame(
                    &mut write_half,
                    Frame::Response {
                        id,
                        result: json!({ "stopReason": "end_turn" }),
                    },
                )
                .await;
            }
            other => {
                write_peer_frame(
                    &mut write_half,
                    Frame::Error {
                        id,
                        error: holon_acp::RpcError {
                            code: -32601,
                            message: format!("unsupported method {other}"),
                            data: None,
                        },
                    },
                )
                .await;
            }
        }
    }
}

fn antigravity_binding() -> AcpDriverBinding {
    AcpDriverBinding {
        profile: holon_acp::antigravity::NAME.into(),
        role: None,
    }
}

#[tokio::test]
async fn acp_conversation_progress_precedes_one_final_result() {
    use crate::domain::conversation::{ConversationActivity, ConversationChange, ExecutionState};
    use crate::types::{
        AdmissionContext, AgentExecutionDriver, AgentExecutionDriverKind, ControlAction,
        MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    };

    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let gates = Arc::new(TestPromptGates::default());
    install_test_peer_with_gates(&runtime, TestPeerConfig::default(), 0, Some(gates.clone())).await;
    runtime
        .apply_execution_driver(AgentExecutionDriver {
            kind: AgentExecutionDriverKind::Acp,
            harness_profile: Some(holon_acp::antigravity::NAME.into()),
            role: None,
        })
        .await
        .unwrap();
    runtime
        .enqueue(
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("control".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "Check progress".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::HttpControlPrompt,
                AdmissionContext::ControlAuthenticated,
            ),
        )
        .await
        .unwrap();
    let conversation = runtime.runtime_db().conversation();
    let snapshot = || {
        conversation
            .summary_snapshot("default", 10, None, "test", "public")
            .unwrap()
            .unwrap()
    };
    let before = snapshot().snapshot_cursor;
    let runner = tokio::spawn(runtime.clone().run());
    let read = |after: &str| {
        conversation
            .change_batch("default", Some(after), 256, 64, "test", "public")
            .unwrap()
            .unwrap()
    };
    let active = || {
        let turn = snapshot().value.active_turns.into_iter().next().unwrap();
        assert!(matches!(turn.execution, ExecutionState::Active));
        assert!(turn.brief_ids.is_empty());
        assert!(runtime.storage().read_recent_briefs(10).unwrap().is_empty());
        turn.turn_id
    };
    let tool = |changes: &[ConversationChange]| {
        changes.iter().find_map(|change| match change {
            ConversationChange::ActivityUpsert {
                activity: ConversationActivity::Tool(item),
                ..
            } => Some(item.clone()),
            _ => None,
        })
    };
    let tick = || tokio::time::sleep(Duration::from_millis(10));
    let (started, assistant_key, start_checkpoint) =
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let batch = read(&before);
                    let assistant = batch.changes.iter().find_map(|change| match change {
                        ConversationChange::ActivityUpsert {
                            activity: ConversationActivity::Assistant(item),
                            ..
                        } if item.summary == "round 1" => Some(item.key.clone()),
                        _ => None,
                    });
                    if let (Some(started), Some(assistant_key)) = (tool(&batch.changes), assistant)
                    {
                        return (started, assistant_key, batch.checkpoint);
                    }
                    tick().await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "assistant text and tool start must be visible while the prompt is blocked; changes: {:?}",
                    read(&before).changes,
                )
            });
    assert_eq!(started.summary, "ACP tool (execute) · deferred");
    let turn_id = active();

    // Advance wall clock briefly so terminal duration_ms is observably non-zero.
    tokio::time::sleep(Duration::from_millis(15)).await;
    gates.finish_tool.notify_one();
    let (completed, tool_checkpoint) = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let batch = read(&start_checkpoint);
            if let Some(completed) =
                tool(&batch.changes).filter(|item| item.revision > started.revision)
            {
                return (completed, batch.checkpoint);
            }
            tick().await;
        }
    })
    .await
    .expect("tool completion must be visible while the prompt is still blocked");
    assert_eq!(completed.summary, "ACP tool (execute) · success");
    assert_eq!(completed.key, started.key);
    assert!(completed.revision > started.revision);
    assert_eq!(active(), turn_id);
    assert!(!serde_json::to_string(&read(&before).changes)
        .unwrap()
        .contains("PRIVATE_"));

    gates.finish_prompt.notify_one();
    let settled = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let turn = runtime
                .storage()
                .read_turn_by_id(&turn_id)
                .unwrap()
                .unwrap();
            if turn.terminal.is_some() && !turn.produced_brief_ids.is_empty() {
                break turn;
            }
            tick().await;
        }
    })
    .await
    .expect("the final response must settle the existing turn");
    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    assert_eq!(briefs.len(), 1);
    assert_eq!(settled.produced_brief_ids, [briefs[0].id.clone()]);
    assert_eq!(briefs[0].text, "round 1 finished.");
    let final_batch = read(&tool_checkpoint);
    assert!(tool(&final_batch.changes).is_none());
    // The stream invalidates detail after settlement instead of sending
    // the terminal activity page inline.
    assert!(final_batch.changes.iter().any(|change| matches!(
        change,
        ConversationChange::DetailInvalidated { turn_id: id, .. } if id == &turn_id
    )));
    let detail = conversation
        .activities("default", &turn_id, 64, None, None)
        .unwrap()
        .unwrap();
    let assistant: Vec<_> = detail
        .activities
        .iter()
        .filter_map(|activity| match activity {
            ConversationActivity::Assistant(item) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(assistant.len(), 1);
    assert_eq!(assistant[0].key, assistant_key);
    assert!(assistant[0].summary.contains("finished."));
    let tools: Vec<_> = detail
        .activities
        .iter()
        .filter_map(|activity| match activity {
            ConversationActivity::Tool(item) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(tools, [&completed]);
    assert!(!serde_json::to_string(&detail)
        .unwrap()
        .contains("PRIVATE_THOUGHT"));
    assert!(!briefs[0].text.contains("PRIVATE_THOUGHT"));

    let persisted_tools = runtime
        .runtime_db()
        .evidence()
        .tool_executions_for_turn("default", &turn_id)
        .unwrap();
    assert_eq!(persisted_tools.len(), 1);
    assert_eq!(persisted_tools[0].summary, "PRIVATE_TITLE");
    assert_eq!(persisted_tools[0].input, json!({"secret": "PRIVATE_INPUT"}));
    assert_eq!(
        persisted_tools[0].output,
        json!({"secret": "PRIVATE_OUTPUT"})
    );
    assert!(
        persisted_tools[0].duration_ms > 0,
        "terminal ACP tool execution must compute duration_ms"
    );
    runtime.control(ControlAction::Stop).await.unwrap();
    runner.await.unwrap().unwrap();
}

#[tokio::test]
async fn acp_live_progress_falls_back_to_tool_name_and_bounds_large_payloads() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let turn = AcpTurnMetadata::resolve(
        Some("turn-acp-tools"),
        1,
        None,
        None,
        None,
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .unwrap();
    let mut live = AcpLiveProgress::new("default", "sess-tools", &turn);

    // 1. Missing title with explicit payload toolName falls back to toolName,
    // and oversized rawInput is bounded rather than dropped or overflowing.
    let large_text = "x".repeat(ACP_TOOL_PAYLOAD_MAX_BYTES + 2048);
    let mut extra = Map::new();
    extra.insert("toolName".into(), json!("read_file"));
    assert!(live
        .record(
            &runtime,
            &turn,
            &SessionUpdate::ToolCall {
                tool_call: ToolCall {
                    tool_call_id: "call-1".into(),
                    title: Some("   ".into()),
                    kind: Some("read".into()),
                    status: Some(ToolCallStatus::InProgress),
                    raw_input: Some(json!({ "blob": large_text })),
                    extra,
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap());

    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(live
        .record(
            &runtime,
            &turn,
            &SessionUpdate::ToolCallUpdate {
                tool_call_update: ToolCallUpdate {
                    tool_call_id: "call-1".into(),
                    title: Some("Read README.md".into()),
                    status: Some(ToolCallStatus::Completed),
                    content: Some(json!({ "lines": 42 })),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap());

    // 2. Missing both title and payload toolName falls back to `ACP tool (<kind>)`.
    assert!(live
        .record(
            &runtime,
            &turn,
            &SessionUpdate::ToolCall {
                tool_call: ToolCall {
                    tool_call_id: "call-2".into(),
                    title: None,
                    kind: Some("execute".into()),
                    status: Some(ToolCallStatus::Completed),
                    raw_input: Some(json!({ "cmd": "ls" })),
                    raw_output: Some(json!({ "stdout": "ok" })),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap());

    let persisted = runtime
        .runtime_db()
        .evidence()
        .tool_executions_for_turn("default", &turn.turn_id)
        .unwrap();
    assert_eq!(persisted.len(), 2);

    let first = persisted
        .iter()
        .find(|record| record.tool_name == "ACP tool (read)")
        .expect("read tool");
    assert_eq!(first.summary, "Read README.md");
    assert_eq!(first.input["truncated"], json!(true));
    assert!(first.input["original_bytes"].as_u64().unwrap() > ACP_TOOL_PAYLOAD_MAX_BYTES as u64);
    assert_eq!(first.output, json!({ "lines": 42 }));
    assert!(first.duration_ms > 0);

    let second = persisted
        .iter()
        .find(|record| record.tool_name == "ACP tool (execute)")
        .expect("execute tool");
    assert_eq!(second.summary, "ACP tool (execute)");
    assert_ne!(second.summary, "Tool observed via ACP");
    assert_eq!(second.input, json!({ "cmd": "ls" }));
    assert_eq!(second.output, json!({ "stdout": "ok" }));
}

async fn turn(runtime: &RuntimeHandle, execution: &EffectiveExecution, prompt: &str) -> String {
    turn_with_authority(
        runtime,
        execution,
        prompt,
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .await
}

async fn turn_with_authority(
    runtime: &RuntimeHandle,
    execution: &EffectiveExecution,
    prompt: &str,
    authority_class: crate::types::AuthorityClass,
) -> String {
    let agent_id = runtime.agent_id().await.expect("agent id");
    let turn =
        AcpTurnMetadata::resolve(Some("turn-acp-test"), 0, None, None, None, authority_class)
            .expect("turn metadata");
    runtime
        .run_acp_turn(
            &agent_id,
            prompt,
            &[],
            execution,
            &antigravity_binding(),
            &turn,
            CancellationToken::new(),
        )
        .await
        .expect("ACP turn")
        .text
}

fn acp_config(
    disable_telemetry: Option<bool>,
    dangerously_skip_permissions: Option<bool>,
) -> crate::config::AcpConfigFile {
    let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
    overrides.disable_telemetry = disable_telemetry;
    overrides.dangerously_skip_permissions = dangerously_skip_permissions;
    let mut config = crate::config::AcpConfigFile::default();
    config
        .profiles
        .insert(holon_acp::antigravity::NAME.to_string(), overrides);
    config
}

fn acp_config_with_mode(
    permission_mode: &str,
    dangerously_skip_permissions: Option<bool>,
) -> crate::config::AcpConfigFile {
    let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
    overrides.permission_mode = Some(permission_mode.to_string());
    overrides.dangerously_skip_permissions = dangerously_skip_permissions;
    let mut config = crate::config::AcpConfigFile::default();
    config
        .profiles
        .insert(holon_acp::antigravity::NAME.to_string(), overrides);
    config
}

// --- spawn_harness exclusive-environment integration (#4937 AC2) ---

/// Host keys simulating a polluted `holon serve` environment.
const HARNESS_HOST_POLLUTION: &[&str] = &[
    "HOLON_AGENT_ID",
    "HOLON_AGENT_HOME",
    "HOLON_CALLER_AGENT_ID",
    "HOLON_CALLER_SOURCE_TURN_ID",
    "HOLON_CALLER_SOURCE_TASK_ID",
    "HOLON_CALLER_SOURCE_WORK_ITEM_ID",
    "HOLON_CALLER_SOURCE_ACTIVATION_ID",
    "HOLON_CALLER_AUTHORITY_CLASS",
    "HOLON_CONTROL_TOKEN",
    "HOLON_CONTROL_AUTH_MODE",
    "HOLON_EXTERNAL_TRIGGER_URL",
    "HOLON_EXTERNAL_TRIGGER_SCOPE",
    "HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE",
    "HOLON_RUNTIME",
    "NON_ALLOWLIST_MARKER",
];

struct HarnessEnvGuard {
    snapshots: Vec<(String, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

/// Pollutes the host environment with the full set of `HOLON_*` keys a
/// long-lived `holon serve` process may carry, restoring originals on drop.
/// Uses the crate-wide env lock so other env-mutating tests cannot
/// observe this pollution concurrently.
fn pollute_harness_host_env() -> HarnessEnvGuard {
    let lock = crate::test_env::lock_env();
    let mut snapshots = Vec::new();
    for key in HARNESS_HOST_POLLUTION {
        snapshots.push((key.to_string(), std::env::var_os(key)));
        std::env::set_var(key, "host-polluted");
    }
    HarnessEnvGuard {
        snapshots,
        _lock: lock,
    }
}

impl Drop for HarnessEnvGuard {
    fn drop(&mut self) {
        for (key, original) in &self.snapshots {
            match original {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[tokio::test]
async fn spawn_harness_runs_with_exclusive_allowlisted_environment() {
    let (home, workspace) = (tempdir().unwrap(), tempdir().unwrap());
    let runtime = RuntimeHandle::new(
        "agent-a",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    let dir = tempdir().unwrap();
    let exec = execution(dir.path(), true);

    // A stand-in harness that dumps its own environment to a file. It
    // never speaks the ACP protocol; spawn_harness only launches the
    // process and bridges stdio, so the dump is observable after exit.
    let env_out = dir.path().join("harness-env.txt");
    let script = dir.path().join("mock-harness.sh");
    std::fs::write(&script, "#!/bin/sh\nenv > \"$MOCK_HARNESS_ENV_OUT\"\n")
        .expect("write mock harness");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod mock harness");
    }

    let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
    overrides.program = Some(script.to_string_lossy().into_owned());
    let mut profile_env = std::collections::BTreeMap::new();
    profile_env.insert(
        "MOCK_HARNESS_ENV_OUT".to_string(),
        env_out.to_string_lossy().into_owned(),
    );
    // Even a profile-level HOLON_* override must not leak forbidden secrets
    // or spoof caller identity.
    profile_env.insert(
        "HOLON_CONTROL_TOKEN".to_string(),
        "profile-sneak".to_string(),
    );
    profile_env.insert("HOLON_AGENT_ID".to_string(), "spoofed-agent".to_string());
    overrides.env = Some(profile_env);
    let mut config = crate::config::AcpConfigFile::default();
    config
        .profiles
        .insert(holon_acp::antigravity::NAME.to_string(), overrides);

    let _guard = pollute_harness_host_env();

    let profile = resolve_profile(&config, &antigravity_binding(), &exec).expect("profile");
    let gate = Arc::new(unattended_gate(&exec));
    let control_env = runtime
        .resolve_acp_control_env("agent-a", crate::types::AuthorityClass::OperatorInstruction)
        .await
        .expect("resolve control env without trigger");
    let spawned = spawn_harness(&runtime, &profile, &exec, gate.clone(), &control_env)
        .await
        .expect("spawned harness");

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !env_out.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "mock harness never dumped its environment"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = spawned.process.lock().await.wait().await;

    let parse_dump = |path: &std::path::Path| -> std::collections::BTreeMap<String, String> {
        std::fs::read_to_string(path)
            .expect("harness env dump")
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    };
    let seen = parse_dump(&env_out);

    assert_eq!(seen.get("HOLON_RUNTIME").map(String::as_str), Some("1"));
    assert_eq!(
        seen.get("HOLON_HOME").map(String::as_str),
        Some(home.path().to_string_lossy().as_ref())
    );
    assert_eq!(
        seen.get("HOLON_AGENT_ID").map(String::as_str),
        Some("agent-a")
    );
    assert_eq!(
        seen.get("HOLON_AGENT_HOME").map(String::as_str),
        Some(runtime.agent_home().to_string_lossy().as_ref())
    );
    assert_eq!(
        seen.get("HOLON_CALLER_AGENT_ID").map(String::as_str),
        Some("agent-a")
    );
    assert_eq!(
        seen.get("HOLON_CALLER_AUTHORITY_CLASS").map(String::as_str),
        Some("operator_instruction")
    );
    assert!(
        !seen.contains_key("HOLON_EXTERNAL_TRIGGER_URL"),
        "missing default trigger must not inject HOLON_EXTERNAL_TRIGGER_URL: {seen:?}"
    );
    assert!(
        runtime.latest_external_triggers().await.unwrap().is_empty(),
        "spawn_harness must not implicitly create an external trigger"
    );
    for forbidden in [
        "HOLON_CONTROL_TOKEN",
        "HOLON_CONTROL_AUTH_MODE",
        "HOLON_EXTERNAL_TRIGGER_SCOPE",
        "HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE",
        "HOLON_CALLER_SOURCE_TURN_ID",
        "HOLON_CALLER_SOURCE_TASK_ID",
        "HOLON_CALLER_SOURCE_WORK_ITEM_ID",
        "HOLON_CALLER_SOURCE_ACTIVATION_ID",
        "NON_ALLOWLIST_MARKER",
    ] {
        assert!(
            !seen.contains_key(forbidden),
            "forbidden host/profile key `{forbidden}` leaked: {seen:?}"
        );
    }
    for (key, value) in &seen {
        assert_ne!(
            value, "host-polluted",
            "host pollution value leaked under `{key}`: {seen:?}"
        );
        assert_ne!(
            value, "profile-sneak",
            "profile-forged HOLON_CONTROL_TOKEN leaked under `{key}`: {seen:?}"
        );
        assert_ne!(
            value, "spoofed-agent",
            "profile-forged HOLON_AGENT_ID leaked under `{key}`: {seen:?}"
        );
    }
    assert!(
        seen.contains_key("PATH"),
        "allowlisted PATH missing from harness environment: {seen:?}"
    );
    assert_eq!(
        seen.get("MOCK_HARNESS_ENV_OUT").map(String::as_str),
        Some(env_out.to_string_lossy().as_ref()),
        "profile env override missing: {seen:?}"
    );

    // Once the agent has an active default external trigger, spawn_harness
    // injects its exact URL without leaking scope or delivery-mode keys.
    let trigger = runtime
        .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
        .await
        .expect("create default trigger");
    std::fs::remove_file(&env_out).unwrap();
    let control_env_with_trigger = runtime
        .resolve_acp_control_env("agent-a", crate::types::AuthorityClass::IntegrationSignal)
        .await
        .expect("resolve control env with trigger");
    let spawned = spawn_harness(&runtime, &profile, &exec, gate, &control_env_with_trigger)
        .await
        .expect("spawned harness with trigger");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !env_out.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "mock harness never dumped its second environment"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = spawned.process.lock().await.wait().await;
    let seen_with_trigger = parse_dump(&env_out);
    assert_eq!(
        seen_with_trigger
            .get("HOLON_EXTERNAL_TRIGGER_URL")
            .map(String::as_str),
        Some(trigger.trigger_url.as_str())
    );
    assert_eq!(
        seen_with_trigger
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("integration_signal")
    );
    assert!(!seen_with_trigger.contains_key("HOLON_EXTERNAL_TRIGGER_SCOPE"));
    assert!(!seen_with_trigger.contains_key("HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE"));
    assert!(!seen_with_trigger.contains_key("HOLON_CONTROL_TOKEN"));

    // Non-HOLON Unicode env keys whose 6th byte falls inside a multibyte char must not panic.
    assert!(!is_holon_env_key("ABCDEé"));
    assert!(is_holon_env_key("holon_agent_id"));
    assert!(is_holon_env_key("HOLON_CONTROL_TOKEN"));

    // Empty or whitespace-only deployment env values must be omitted rather than
    // injected as blank overrides.
    let env_with_blanks = AcpControlEnv {
        agent_id: "agent-a".to_string(),
        agent_home: runtime.agent_home().to_path_buf(),
        authority_class: crate::types::AuthorityClass::OperatorInstruction,
        external_trigger_url: None,
        deployment_env: vec![
            (
                "HOLON_HOME".to_string(),
                home.path().to_string_lossy().into_owned(),
            ),
            ("HOLON_SOCKET_PATH".to_string(), String::new()),
            ("HOLON_HTTP_ADDR".to_string(), "   ".to_string()),
        ],
    };
    let pairs: std::collections::BTreeMap<String, String> = env_with_blanks
        .to_env_pairs()
        .expect("env pairs")
        .into_iter()
        .collect();
    assert!(pairs.contains_key("HOLON_HOME"));
    assert!(!pairs.contains_key("HOLON_SOCKET_PATH"));
    assert!(!pairs.contains_key("HOLON_HTTP_ADDR"));
}

#[tokio::test]
async fn resident_session_rebuilds_when_authority_class_or_default_trigger_changes() {
    let (home, workspace) = (tempdir().unwrap(), tempdir().unwrap());
    let runtime = RuntimeHandle::new(
        "agent-a",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    // Turns 1 & 2 share identical authority_class and absent trigger -> reuse resident.
    turn_with_authority(
        &runtime,
        &exec,
        "turn-1",
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .await;
    turn_with_authority(
        &runtime,
        &exec,
        "turn-2",
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .await;
    assert_eq!(peer.handshakes(), 1);
    let envs = peer.spawn_envs();
    assert_eq!(envs.len(), 1);
    assert_eq!(
        envs[0]
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("operator_instruction")
    );
    assert!(!envs[0].contains_key("HOLON_EXTERNAL_TRIGGER_URL"));

    // Turn 3 drops authority to ExternalEvidence -> rebuild resident and resume session.
    turn_with_authority(
        &runtime,
        &exec,
        "turn-3",
        crate::types::AuthorityClass::ExternalEvidence,
    )
    .await;
    assert_eq!(peer.handshakes(), 2);
    assert_eq!(peer.method_count("session/resume"), 1);
    let envs = peer.spawn_envs();
    assert_eq!(
        envs[1]
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("external_evidence")
    );

    // Creating a default external trigger -> rebuild resident with the new URL.
    let trigger_1 = runtime
        .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
        .await
        .expect("create default trigger");
    turn_with_authority(
        &runtime,
        &exec,
        "turn-4",
        crate::types::AuthorityClass::ExternalEvidence,
    )
    .await;
    assert_eq!(peer.handshakes(), 3);
    assert_eq!(peer.method_count("session/resume"), 2);
    let envs = peer.spawn_envs();
    assert_eq!(
        envs[2]
            .get("HOLON_EXTERNAL_TRIGGER_URL")
            .map(String::as_str),
        Some(trigger_1.trigger_url.as_str())
    );

    // Rotating the default external trigger -> rebuild resident with the rotated URL.
    let trigger_2 = runtime
        .reset_external_trigger()
        .await
        .expect("rotate default trigger");
    assert_ne!(trigger_1.trigger_url, trigger_2.trigger_url);
    turn_with_authority(
        &runtime,
        &exec,
        "turn-5",
        crate::types::AuthorityClass::ExternalEvidence,
    )
    .await;
    assert_eq!(peer.handshakes(), 4);
    assert_eq!(peer.method_count("session/resume"), 3);
    let envs = peer.spawn_envs();
    assert_eq!(
        envs[3]
            .get("HOLON_EXTERNAL_TRIGGER_URL")
            .map(String::as_str),
        Some(trigger_2.trigger_url.as_str())
    );

    // Revoking the default external trigger -> rebuild resident and remove the URL.
    runtime
        .revoke_external_trigger(&trigger_2.external_trigger_id)
        .await
        .expect("revoke default trigger");
    turn_with_authority(
        &runtime,
        &exec,
        "turn-6",
        crate::types::AuthorityClass::ExternalEvidence,
    )
    .await;
    assert_eq!(peer.handshakes(), 5);
    assert_eq!(peer.method_count("session/resume"), 4);
    let envs = peer.spawn_envs();
    assert!(!envs[4].contains_key("HOLON_EXTERNAL_TRIGGER_URL"));
}

#[tokio::test]
async fn acp_dispatch_injects_effective_authority_for_self_enqueued_followup_vs_operator_prompt() {
    use crate::runtime::LoopControlOptions;
    use crate::types::{
        AdmissionContext, AgentExecutionDriver, AgentExecutionDriverKind, AuthorityClass,
        MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TOOL_ENQUEUE_SUBSYSTEM,
    };

    let make_operator_prompt = |text: &str| {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator-1".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: text.to_string(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        )
    };

    let make_self_enqueued_followup = |text: &str| {
        let message = MessageEnvelope::new(
            "default",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: TOOL_ENQUEUE_SUBSYSTEM.into(),
            },
            AuthorityClass::OperatorInstruction,
            Priority::Next,
            MessageBody::Text {
                text: text.to_string(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        assert_eq!(message.authority_class, AuthorityClass::OperatorInstruction);
        assert_eq!(
            message.effective_authority_class(),
            AuthorityClass::RuntimeInstruction
        );
        message
    };

    // 1. Warm transition along the real ACP dispatch path:
    //    operator prompt -> self-enqueued followup (raw OperatorInstruction) -> operator prompt.
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    runtime
        .apply_execution_driver(AgentExecutionDriver {
            kind: AgentExecutionDriverKind::Acp,
            harness_profile: Some(holon_acp::antigravity::NAME.into()),
            role: None,
        })
        .await
        .unwrap();

    let operator_msg = make_operator_prompt("normal operator prompt");
    runtime
        .process_interactive_message(
            &operator_msg,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .expect("dispatch operator prompt over ACP");

    assert_eq!(peer.handshakes(), 1);
    let envs = peer.spawn_envs();
    assert_eq!(envs.len(), 1);
    assert_eq!(
        envs[0]
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("operator_instruction")
    );
    assert_eq!(
        envs[0].get("HOLON_AGENT_ID").map(String::as_str),
        Some("default")
    );
    assert_eq!(
        envs[0].get("HOLON_CALLER_AGENT_ID").map(String::as_str),
        Some("default")
    );
    assert!(!envs[0].contains_key("HOLON_CONTROL_TOKEN"));

    // A self-enqueued followup whose raw authority_class is OperatorInstruction must
    // inject effective authority (`runtime_instruction`) and rebuild the resident harness
    // rather than reusing the operator_instruction process.
    let followup_msg = make_self_enqueued_followup("self-enqueued followup");
    runtime
        .process_interactive_message(
            &followup_msg,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .expect("dispatch self-enqueued followup over ACP");

    // Confirm the persisted queue message kept raw OperatorInstruction so the downgrade
    // genuinely happened via effective_authority_class() during ACP dispatch.
    let persisted_followup = runtime
        .storage()
        .read_message_by_id(&followup_msg.id)
        .unwrap()
        .expect("persisted followup message");
    assert_eq!(
        persisted_followup.authority_class,
        AuthorityClass::OperatorInstruction
    );
    assert_eq!(
        persisted_followup.effective_authority_class(),
        AuthorityClass::RuntimeInstruction
    );

    assert_eq!(
        peer.handshakes(),
        2,
        "self-enqueued followup must rebuild the resident harness from operator_instruction to runtime_instruction"
    );
    assert_eq!(peer.method_count("session/resume"), 1);
    let envs = peer.spawn_envs();
    assert_eq!(envs.len(), 2);
    assert_eq!(
        envs[1]
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("runtime_instruction")
    );
    assert_eq!(
        envs[1].get("HOLON_AGENT_ID").map(String::as_str),
        Some("default")
    );
    assert_eq!(
        envs[1].get("HOLON_CALLER_AGENT_ID").map(String::as_str),
        Some("default")
    );
    assert!(!envs[1].contains_key("HOLON_CONTROL_TOKEN"));

    // Subsequent operator prompt rebuilds back to operator_instruction.
    let operator_msg_2 = make_operator_prompt("second operator prompt");
    runtime
        .process_interactive_message(
            &operator_msg_2,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .expect("dispatch second operator prompt over ACP");

    assert_eq!(peer.handshakes(), 3);
    assert_eq!(peer.method_count("session/resume"), 2);
    let envs = peer.spawn_envs();
    assert_eq!(envs.len(), 3);
    assert_eq!(
        envs[2]
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("operator_instruction")
    );

    // 2. Cold start with a self-enqueued followup as the first ACP turn on a fresh
    //    isolated runtime still injects effective authority (`runtime_instruction`).
    let (_cold_home, _cold_workspace, cold_runtime) = acp_continuity_runtime();
    let cold_peer = install_test_peer(
        &cold_runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    cold_runtime
        .apply_execution_driver(AgentExecutionDriver {
            kind: AgentExecutionDriverKind::Acp,
            harness_profile: Some(holon_acp::antigravity::NAME.into()),
            role: None,
        })
        .await
        .unwrap();

    let cold_followup = make_self_enqueued_followup("cold self-enqueued followup");
    cold_runtime
        .process_interactive_message(
            &cold_followup,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .expect("dispatch cold self-enqueued followup over ACP");

    assert_eq!(cold_peer.handshakes(), 1);
    let cold_envs = cold_peer.spawn_envs();
    assert_eq!(cold_envs.len(), 1);
    assert_eq!(
        cold_envs[0]
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("runtime_instruction")
    );
}

#[test]
fn launch_policy_controls_telemetry_and_permission_bypass() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exec = execution(dir.path(), true);

    for (
        case,
        config,
        expect_interactive,
        expect_disable_telemetry,
        expect_bypass,
        expected_source,
        reject_injected_bypass,
    ) in [
        (
            "unattended_default",
            crate::config::AcpConfigFile::default(),
            false,
            true,
            true,
            AcpPermissionBypassSource::ProfileDefault,
            false,
        ),
        (
            "explicit_config_disabled",
            acp_config(Some(false), Some(false)),
            false,
            false,
            false,
            AcpPermissionBypassSource::Config,
            true,
        ),
        (
            "interactive_default",
            acp_config_with_mode("interactive", None),
            true,
            true,
            false,
            AcpPermissionBypassSource::InteractiveDefault,
            false,
        ),
        (
            "interactive_explicit_bypass",
            acp_config_with_mode("interactive", Some(true)),
            true,
            true,
            true,
            AcpPermissionBypassSource::Config,
            false,
        ),
    ] {
        let profile = resolve_profile(&config, &antigravity_binding(), &exec)
            .unwrap_or_else(|err| panic!("case={case}: profile resolve failed: {err}"));
        assert_eq!(
            profile.permission_mode.is_interactive(),
            expect_interactive,
            "case={case}"
        );
        assert_eq!(
            profile.disable_telemetry, expect_disable_telemetry,
            "case={case}"
        );
        assert_eq!(
            profile.dangerously_skip_permissions, expect_bypass,
            "case={case}"
        );
        assert_eq!(
            profile.permission_bypass_source, expected_source,
            "case={case}"
        );
        assert_eq!(profile.sandbox, SandboxMode::FullAccess, "case={case}");

        let (request, _env) = launch_request(&profile, &exec).expect("launch request");
        let launch = profile.spec.build_launch(&request);
        assert!(
            !launch.args.iter().any(|arg| arg == "--sandbox"),
            "case={case}"
        );
        assert_eq!(
            launch.args.iter().any(|arg| arg == "--disable-telemetry"),
            expect_disable_telemetry,
            "case={case}"
        );
        assert_eq!(
            launch
                .args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions"),
            expect_bypass,
            "case={case}"
        );
        ensure_permission_gate_preserved(&launch, &profile)
            .unwrap_or_else(|err| panic!("case={case}: unexpected gate rejection: {err}"));

        if reject_injected_bypass {
            let mut injected = launch.clone();
            injected.args.push("--dangerously-skip-permissions".into());
            let error = ensure_permission_gate_preserved(&injected, &profile).expect_err(&format!(
                "case={case}: an undeclared bypass must be rejected"
            ));
            assert!(
                error.to_string().contains("dangerously_skip_permissions"),
                "case={case}: unexpected error: {error}"
            );
        }
    }
}

#[test]
fn antigravity_sandbox_defaults_to_full_access_and_remains_opt_in() {
    let dir = tempfile::tempdir().expect("tempdir");
    for writable in [false, true] {
        let exec = execution(dir.path(), writable);
        let profile = resolve_profile(
            &crate::config::AcpConfigFile::default(),
            &antigravity_binding(),
            &exec,
        )
        .expect("profile");
        assert_eq!(profile.sandbox, SandboxMode::FullAccess);
        let (request, _env) = launch_request(&profile, &exec).expect("launch request");
        let launch = profile.spec.build_launch(&request);
        assert!(
            !launch.args.iter().any(|arg| arg == "--sandbox"),
            "writable={writable} should not pass --sandbox by default"
        );
    }

    for mode in ["workspace_write", "read_only"] {
        let exec = execution(dir.path(), true);
        let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
        overrides.sandbox = Some(mode.into());
        let mut config = crate::config::AcpConfigFile::default();
        config
            .profiles
            .insert(holon_acp::antigravity::NAME.into(), overrides);
        let profile = resolve_profile(&config, &antigravity_binding(), &exec).expect("profile");
        let (request, _env) = launch_request(&profile, &exec).expect("launch request");
        let launch = profile.spec.build_launch(&request);
        assert!(
            launch.args.iter().any(|arg| arg == "--sandbox"),
            "explicit sandbox={mode} should opt in to --sandbox"
        );
    }
}

#[tokio::test]
async fn permission_gate_decision_is_audited_once_per_turn() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: false,
            ..TestPeerConfig::default()
        },
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    turn(&runtime, &exec, "audit the launch decision").await;

    let connection = runtime.runtime_db().connection().unwrap();
    let (count, payload): (i64, String) = connection
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(data_json), '') FROM audit_events \
                 WHERE kind = 'acp_permission_gate_disabled'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(count, 1, "one explicit marker per turn");
    let payload: Value = serde_json::from_str(&payload).expect("audit payload");
    let data = &payload["data"];
    assert_eq!(data["acp_profile"], "antigravity");
    assert_eq!(data["turn_id"], "turn-acp-test");
    assert_eq!(data["flag"], "--dangerously-skip-permissions");
    assert_eq!(data["decision_source"], "profile_default");
    assert_eq!(data["permission_mode"], "unattended");
    assert_eq!(data["telemetry_disabled"], true);
}

#[tokio::test]
async fn harness_authentication_failure_settles_as_structured_auth_error() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    install_test_peer(
        &runtime,
        TestPeerConfig {
            prompt_error: Some(holon_acp::RpcError {
                code: holon_acp::AUTHENTICATION_REQUIRED,
                message: "Authentication required".into(),
                data: Some(json!({
                    "authMethods": [{"id": "oauth-personal"}, {"id": "terminal-login"}],
                })),
            }),
            ..TestPeerConfig::default()
        },
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);
    let turn_metadata = AcpTurnMetadata::resolve(
        Some("turn-acp-test"),
        0,
        None,
        None,
        None,
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .expect("turn metadata");

    let outcome = runtime
        .run_acp_turn(
            "default",
            "authenticate me",
            &[],
            &exec,
            &antigravity_binding(),
            &turn_metadata,
            CancellationToken::new(),
        )
        .await;
    let error = match outcome {
        Ok(_) => panic!("the harness rejected the prompt as unauthenticated"),
        Err(error) => error,
    };

    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "auth_error");
    assert!(!descriptor.retryable);
    assert!(
        descriptor.operator_message.contains("antigravity"),
        "the message names the harness: {}",
        descriptor.operator_message
    );
    assert!(
        descriptor.operator_message.contains("oauth-personal")
            && descriptor.operator_message.contains("terminal-login"),
        "the message carries the advertised auth methods: {}",
        descriptor.operator_message
    );
    assert!(
        descriptor.operator_message.contains("agy acp --login"),
        "the message carries the harness recovery hint: {}",
        descriptor.operator_message
    );
    assert!(descriptor
        .recovery_hint
        .as_deref()
        .is_some_and(|hint| hint.contains("agy acp --login")));
    assert!(
        !descriptor
            .operator_message
            .contains("check provider authentication"),
        "provider credential wording must not leak into harness auth failures"
    );
}

#[tokio::test]
async fn resident_session_reuses_one_peer_across_turns_without_replaying_history() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let execution = execution(root.path(), true);

    turn(&runtime, &execution, "first request").await;
    turn(&runtime, &execution, "second request").await;

    assert_eq!(peer.handshakes(), 1, "the resident peer is handshaken once");
    assert_eq!(peer.method_count("session/new"), 1);
    assert_eq!(peer.method_count("session/prompt"), 2);
    let prompts = peer.prompts();
    assert_eq!(prompts[0].0, prompts[1].0, "both rounds share one session");
    assert!(prompts[1].1.contains("second request"));
    assert!(
        !prompts[1].1.contains("first request"),
        "the peer must not receive replayed ledger history: {}",
        prompts[1].1
    );
    assert!(
        !prompts[1].1.contains("<runtime_context>"),
        "the internal context envelope must never reach the peer: {}",
        prompts[1].1
    );
}

#[tokio::test]
async fn idle_retirement_resumes_the_persisted_session_on_a_fresh_peer() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let execution = execution(root.path(), true);

    turn(&runtime, &execution, "first request").await;
    let persisted = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state is persisted");
    runtime.retire_acp_session("idle-retirement").await;

    turn(&runtime, &execution, "second request").await;

    assert_eq!(peer.handshakes(), 2, "retirement forces a new handshake");
    assert_eq!(
        peer.method_count("session/new"),
        1,
        "no session is recreated"
    );
    assert_eq!(peer.method_count("session/resume"), 1);
    assert_eq!(
        peer.resumed_sessions(),
        vec![persisted.resume_session_id.clone()]
    );
    assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
}

#[tokio::test]
async fn missing_upstream_session_rotates_to_session_new_with_a_bounded_handoff() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let execution = execution(root.path(), true);

    turn(&runtime, &execution, "first request").await;
    let first = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state is persisted");
    runtime.retire_acp_session("idle-retirement").await;
    runtime
        .update_agent_state(|state| {
            state.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
                turn_id: "turn-prior".into(),
                turn_index: 1,
                kind: crate::types::TurnTerminalKind::Completed,
                reason: None,
                last_assistant_message: Some("prior delegated summary".into()),
                no_brief_reason: None,
                checkpoint: None,
                completed_at: chrono::Utc::now(),
                duration_ms: 1,
            });
            Ok(())
        })
        .await
        .unwrap();
    // The next peer no longer knows the persisted session.
    let resumed = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: true,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;

    turn(&runtime, &execution, "second request").await;

    assert_eq!(peer.method_count("session/new"), 1);
    assert_eq!(resumed.method_count("session/resume"), 1);
    assert_eq!(resumed.method_count("session/new"), 1);
    assert_eq!(
        resumed.resumed_sessions(),
        vec![first.resume_session_id.clone()]
    );
    let rotated = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("rotated session state is persisted");
    assert_eq!(
        resumed.new_sessions(),
        vec![rotated.resume_session_id.clone()]
    );
    assert_ne!(rotated.resume_session_id, first.resume_session_id);
    let prompt = resumed.prompts().pop().expect("a prompt was sent").1;
    assert!(
        prompt.contains("Bounded handoff from the previous ACP session:"),
        "the degraded path injects the bounded handoff: {prompt}"
    );
    assert!(prompt.contains("prior delegated summary"));
    assert!(prompt.contains("second request"));

    let connection = runtime.runtime_db().connection().unwrap();
    let rotations: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE kind = 'acp_session_rotated'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rotations, 1, "the rotation is audited");
}

#[tokio::test]
async fn permission_downgrade_rebuilds_the_resident_and_resumes_the_session() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let writable = execution(root.path(), true);
    let read_only = execution(root.path(), false);

    turn(&runtime, &writable, "first request").await;
    let persisted = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state is persisted");
    turn(&runtime, &read_only, "second request").await;

    assert_eq!(
        peer.handshakes(),
        2,
        "a downgraded permission posture must not reuse the old gate"
    );
    assert_eq!(
        peer.method_count("session/new"),
        1,
        "the conversation continues instead of restarting"
    );
    assert_eq!(peer.method_count("session/resume"), 1);
    assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
}

#[tokio::test]
async fn reloaded_launch_switches_rebuild_the_resident_session() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    turn(&runtime, &exec, "first request").await;
    let persisted = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state is persisted");

    // A hot config reload closes the bypass, but the running process still
    // carries the old flag; the resident must be rebuilt for the decision
    // to take effect and to keep the audit evidence truthful.
    runtime.set_acp_config_for_test(acp_config(None, Some(false)));
    turn(&runtime, &exec, "second request").await;

    assert_eq!(
        peer.handshakes(),
        2,
        "a switched launch decision must not reuse the old process"
    );
    assert_eq!(peer.method_count("session/resume"), 1);
    assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
}

#[tokio::test]
async fn hot_config_reload_switching_sandbox_rebuilds_resident_and_resumes() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    turn(&runtime, &exec, "first request").await;
    let persisted = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state is persisted");

    let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
    overrides.sandbox = Some("workspace_write".into());
    let mut config = crate::config::AcpConfigFile::default();
    config
        .profiles
        .insert(holon_acp::antigravity::NAME.into(), overrides);
    runtime.set_acp_config_for_test(config);
    turn(&runtime, &exec, "second request").await;

    assert_eq!(
        peer.handshakes(),
        2,
        "switching sandbox config must rebuild the resident process"
    );
    assert_eq!(peer.method_count("session/resume"), 1);
    assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
}

#[tokio::test]
async fn dead_resident_process_is_replaced_and_the_session_resumes() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer_with(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
        1,
    )
    .await;
    let root = tempdir().unwrap();
    let execution = execution(root.path(), true);

    turn(&runtime, &execution, "first request").await;
    let persisted = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state is persisted");
    turn(&runtime, &execution, "second request").await;

    assert_eq!(peer.handshakes(), 2, "a dead resident is replaced");
    assert_eq!(peer.method_count("session/resume"), 1);
    assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
}

#[tokio::test]
async fn permission_gate_drains_recorded_decisions_between_turns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = unattended_gate(&execution(dir.path(), true));
    let request = PermissionRequest {
        session_id: "s".into(),
        tool_call: json!({"toolCallId": "call-1", "kind": "read"}),
        options: vec![PermissionOption {
            option_id: "allow_once".into(),
            name: "Allow once".into(),
            kind: None,
        }],
    };

    assert!(matches!(
        gate.decide(&request).await,
        PermissionOutcome::Selected { .. }
    ));
    assert!(matches!(
        gate.decide(&request).await,
        PermissionOutcome::Selected { .. }
    ));
    assert_eq!(gate.drain().len(), 2, "one turn sees only its decisions");
    assert!(
        gate.drain().is_empty(),
        "a resident gate must not replay earlier turns"
    );
}

fn read_request(id: &str, path: &std::path::Path) -> PermissionRequest {
    PermissionRequest {
        session_id: "s".into(),
        tool_call: json!({
            "toolCallId": id,
            "kind": "read",
            "rawInput": {"path": path},
        }),
        options: vec![
            PermissionOption {
                option_id: "allow_once".into(),
                name: "Allow once".into(),
                kind: None,
            },
            PermissionOption {
                option_id: "allow_always".into(),
                name: "Allow for session".into(),
                kind: None,
            },
        ],
    }
}

#[tokio::test]
async fn session_grant_matches_only_the_same_tool_kind_and_path_set() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = unattended_gate(&execution(dir.path(), true));
    let inside = dir.path().join("src/lib.rs");
    let first = read_request("call-1", &inside);
    let _ = gate.decide(&first).await;
    gate.record_grant(gate.request_scope(&first));

    let repeated = read_request("call-2", &inside);
    assert!(matches!(
        gate.decide(&repeated).await,
        PermissionOutcome::Selected { .. }
    ));
    let decisions = gate.drain();
    assert_eq!(decisions.last().unwrap()["reason"], "session_grant_matches");
    assert_eq!(gate.grants().len(), 1);

    // A different path is a different scope, so it falls back to the
    // ordinary inside-root decision instead of reusing the grant.
    let other = read_request("call-3", &dir.path().join("src/other.rs"));
    assert!(matches!(
        gate.decide(&other).await,
        PermissionOutcome::Selected { .. }
    ));
    assert_eq!(
        gate.drain()[0]["reason"],
        "request_stays_inside_the_bound_execution_scope"
    );
}

struct FakeInteraction {
    permission: Option<AcpPermissionDecisionKind>,
    elicitation: Option<AcpInteractionResolution>,
    permission_calls: AtomicUsize,
}

#[async_trait::async_trait]
impl AcpInteractionChannel for FakeInteraction {
    async fn ask_permission(
        &self,
        _session_id: &str,
        _request: &PermissionRequest,
        _scope: AcpGrantScope,
    ) -> Option<AcpPermissionDecisionKind> {
        self.permission_calls.fetch_add(1, Ordering::SeqCst);
        self.permission
    }

    async fn ask_elicitation(
        &self,
        _session_id: &str,
        _request: &ElicitationRequest,
    ) -> Option<AcpInteractionResolution> {
        self.elicitation.clone()
    }
}

fn interactive_gate(
    execution: &EffectiveExecution,
    interaction: Arc<FakeInteraction>,
) -> AcpPermissionGate {
    AcpPermissionGate::new(execution, AcpPermissionMode::Interactive, Some(interaction))
}

#[tokio::test]
async fn interactive_allow_always_records_one_session_grant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let interaction = Arc::new(FakeInteraction {
        permission: Some(AcpPermissionDecisionKind::AllowAlways),
        elicitation: None,
        permission_calls: AtomicUsize::new(0),
    });
    let gate = interactive_gate(&execution(dir.path(), true), Arc::clone(&interaction));
    let request = read_request("call-1", &dir.path().join("src/lib.rs"));
    assert!(matches!(
        gate.decide(&request).await,
        PermissionOutcome::Selected { option_id } if option_id == "allow_always"
    ));
    assert_eq!(gate.grants().len(), 1);

    let repeated = read_request("call-2", &dir.path().join("src/lib.rs"));
    assert!(matches!(
        gate.decide(&repeated).await,
        PermissionOutcome::Selected { .. }
    ));
    assert_eq!(
        interaction.permission_calls.load(Ordering::SeqCst),
        1,
        "a session grant must settle without asking again"
    );
}

#[tokio::test]
async fn interactive_timeout_falls_back_to_rejection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let interaction = Arc::new(FakeInteraction {
        permission: None,
        elicitation: None,
        permission_calls: AtomicUsize::new(0),
    });
    let gate = interactive_gate(&execution(dir.path(), true), interaction);
    let outcome = gate
        .decide(&read_request("call-1", &dir.path().join("src/lib.rs")))
        .await;
    assert_eq!(outcome, PermissionOutcome::Cancelled);
    assert_eq!(
        gate.drain()[0]["reason"],
        "interaction_timeout_or_cancelled"
    );
}

#[test]
fn parses_operator_interaction_resolution_bodies() {
    assert_eq!(
        parse_interaction_resolution(&json!({"decision": "allow_always"})).unwrap(),
        AcpInteractionResolution::Permission(AcpPermissionDecisionKind::AllowAlways)
    );
    assert_eq!(
        parse_interaction_resolution(&json!({"action": "accept", "content": {"a": 1}})).unwrap(),
        AcpInteractionResolution::Elicitation(ElicitationResponse::Accept {
            content: Some(json!({"a": 1})),
        })
    );
    assert!(parse_interaction_resolution(&json!({"decision": "maybe"})).is_err());
    assert!(parse_interaction_resolution(&json!({})).is_err());
}

#[tokio::test]
async fn acp_interaction_registration_rejects_mismatched_owner_without_side_effects() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let (responder, _receiver) = tokio::sync::oneshot::channel();
    let error = runtime
        .register_acp_interaction(PendingAcpInteraction {
            id: "acpint-owner-check".into(),
            agent_id: "different-agent".into(),
            session_id: "s1".into(),
            created_at: chrono::Utc::now(),
            request: AcpInteractionRequest::Elicitation {
                message: "q".into(),
                requested_schema: None,
                tool_call_id: None,
            },
            responder,
            roster_prompt: None,
        })
        .await
        .expect_err("reject an interaction owned by a different agent");
    assert_eq!(
        error.to_string(),
        "ACP interaction agent does not match the runtime agent"
    );
    assert!(runtime.inner.acp_interactions.lock().await.is_empty());
    let events = runtime
        .inner
        .runtime_db
        .audit_events()
        .recent(None, 32)
        .expect("read audit events");
    assert!(!events
        .iter()
        .any(|event| event.kind == "acp_interaction_requested"));
}

#[tokio::test]
async fn live_acp_prompts_project_stable_roster_attention_until_settlement() -> Result<()> {
    use holon_domain::OperatorAttentionKind;

    let home = tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    let host =
        crate::host::RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    host.ensure_default_agent_identity()?;
    let runtime = host.default_runtime().await?;
    let agent_id = runtime.instance_agent_id();
    let attention = || -> Result<_> {
        Ok(host
            .agent_roster_snapshot()?
            .agents
            .into_iter()
            .find(|entry| entry.agent.identity.agent_id == agent_id)
            .context("missing ACP test agent")?
            .agent
            .roster
            .operator_attention)
    };
    assert!(attention()?.is_none());
    let broker =
        AcpInteractionBroker::new(Arc::downgrade(&runtime.inner), agent_id, Duration::ZERO);
    let permission = AcpInteractionRequest::Permission {
        tool_call: json!({"title": "not part of roster attention"}),
        options: vec![],
        scope: AcpGrantScope::default(),
    };
    let elicitation = AcpInteractionRequest::Elicitation {
        message: "not part of roster attention".into(),
        requested_schema: None,
        tool_call_id: None,
    };
    for (request, reason) in [
        (permission, "ACP permission approval required"),
        (elicitation, "ACP elicitation response required"),
    ] {
        let created_at = chrono::Utc::now();
        let (responder, _receiver) = tokio::sync::oneshot::channel();
        runtime
            .register_acp_interaction(PendingAcpInteraction {
                id: "acpint-roster".into(),
                agent_id: agent_id.into(),
                session_id: "s1".into(),
                created_at,
                request: request.clone(),
                responder,
                roster_prompt: None,
            })
            .await?;
        let first = attention()?.context("missing prompt attention")?;
        assert_eq!(first.kind, OperatorAttentionKind::WaitingForOperator);
        assert_eq!(first.since, created_at);
        assert_eq!(first.reason, reason);
        assert_eq!(attention()?, Some(first));
        let response = match request {
            AcpInteractionRequest::Permission { .. } => json!({"decision": "reject_once"}),
            AcpInteractionRequest::Elicitation { .. } => json!({"action": "decline"}),
        };
        assert_eq!(
            runtime
                .resolve_acp_interaction_decision("acpint-roster", &response)
                .await?,
            AcpInteractionOutcome::Resolved
        );
        assert!(attention()?.is_none());
        assert!(broker.ask("s1", request).await.is_none());
        assert!(
            attention()?.is_none(),
            "timed-out prompt must leave the roster"
        );
    }
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn timed_out_interaction_is_removed_from_the_pending_list() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let broker = AcpInteractionBroker::new(
        Arc::downgrade(&runtime.inner),
        "default",
        std::time::Duration::from_millis(20),
    );
    let request = ElicitationRequest {
        session_id: "s1".into(),
        mode: "form".into(),
        message: "need input".into(),
        requested_schema: Some(json!({"type": "object"})),
        tool_call_id: None,
    };
    assert_eq!(broker.ask_elicitation("s1", &request).await, None);
    assert!(
        runtime.pending_acp_interactions().await.is_empty(),
        "a timed-out interaction must not linger in the pending list"
    );
}

#[tokio::test]
async fn resolution_distinguishes_settled_from_unknown() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let (responder, _receiver) = tokio::sync::oneshot::channel();
    let id = "acpint-settled";
    runtime
        .register_acp_interaction(PendingAcpInteraction {
            id: id.to_string(),
            agent_id: "default".into(),
            session_id: "s1".into(),
            created_at: chrono::Utc::now(),
            request: AcpInteractionRequest::Elicitation {
                message: "q".into(),
                requested_schema: None,
                tool_call_id: None,
            },
            responder,
            roster_prompt: None,
        })
        .await
        .expect("register interaction");
    runtime
        .settle_acp_interaction(id, AcpSettledReason::TimedOut)
        .await;
    assert!(runtime.pending_acp_interactions().await.is_empty());
    assert_eq!(
        runtime
            .resolve_acp_interaction_decision(id, &json!({"action": "decline"}))
            .await
            .expect("resolve settled"),
        AcpInteractionOutcome::AlreadySettled("timed_out")
    );
    assert_eq!(
        runtime
            .resolve_acp_interaction_decision("acpint-missing", &json!({"action": "decline"}))
            .await
            .expect("resolve unknown"),
        AcpInteractionOutcome::Unknown
    );
}

#[tokio::test]
async fn elicitation_request_round_trips_through_the_control_plane() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let broker = AcpInteractionBroker::new(
        Arc::downgrade(&runtime.inner),
        "default",
        std::time::Duration::from_secs(5),
    );
    let request = ElicitationRequest {
        session_id: "s1".into(),
        mode: "form".into(),
        message: "choose".into(),
        requested_schema: Some(json!({"type": "object"})),
        tool_call_id: Some("call-1".into()),
    };
    let ask = broker.ask_elicitation("s1", &request);
    let answer = async {
        loop {
            let pending = runtime.pending_acp_interactions().await;
            if let Some(view) = pending.first() {
                assert_eq!(view["agent_id"], "default");
                let id = view["interaction_id"]
                    .as_str()
                    .expect("interaction id")
                    .to_string();
                return runtime
                    .resolve_acp_interaction_decision(
                        &id,
                        &json!({"action": "accept", "content": {"choice": "a"}}),
                    )
                    .await
                    .expect("resolve elicitation");
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    let (asked, outcome) = tokio::join!(ask, answer);
    assert_eq!(outcome, AcpInteractionOutcome::Resolved);
    assert_eq!(
        asked,
        Some(AcpInteractionResolution::Elicitation(
            ElicitationResponse::Accept {
                content: Some(json!({"choice": "a"})),
            }
        ))
    );
    assert!(
        runtime.pending_acp_interactions().await.is_empty(),
        "a resolved interaction leaves the pending list"
    );
}

#[tokio::test]
async fn session_grants_survive_resume_and_drop_on_rotation() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let grant = crate::types::AcpSessionGrant {
        tool_kind: Some("read".into()),
        path_scope: Some("/root/src/lib.rs".into()),
        trust_domain: "/root".into(),
    };
    runtime
        .persist_acp_session_state("antigravity", "sess-1", "/root", &[], None, None)
        .await
        .expect("seed session state");
    runtime
        .persist_acp_session_grants("sess-1", vec![grant.clone()])
        .await
        .expect("persist grant");
    let stored = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state")
        .session_grants;
    assert_eq!(stored, vec![grant.clone()]);

    // Resuming the same logical session keeps its grants.
    runtime
        .persist_acp_session_state("antigravity", "sess-1", "/root", &[], None, None)
        .await
        .unwrap();
    let resumed = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state")
        .session_grants;
    assert_eq!(resumed, vec![grant.clone()], "resume keeps grants");

    // A different session id starts empty and rejects stale writes.
    runtime
        .persist_acp_session_state("antigravity", "sess-2", "/root", &[], None, None)
        .await
        .unwrap();
    runtime
        .persist_acp_session_grants("sess-1", vec![grant])
        .await
        .unwrap();
    let rotated = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state")
        .session_grants;
    assert!(
        rotated.is_empty(),
        "a rotated session must not inherit grants"
    );
}

#[tokio::test]
async fn loaded_session_grants_answer_without_the_channel() {
    let dir = tempfile::tempdir().expect("tempdir");
    let execution = execution(dir.path(), true);
    let interaction = Arc::new(FakeInteraction {
        permission: Some(AcpPermissionDecisionKind::AllowOnce),
        elicitation: None,
        permission_calls: AtomicUsize::new(0),
    });
    let gate = interactive_gate(&execution, Arc::clone(&interaction));
    let request = read_request("call-1", &dir.path().join("src/lib.rs"));
    let grant = gate.request_scope(&request).to_grant(&gate.trust_domain);
    gate.load_grants(&[grant]);
    assert!(matches!(
        gate.decide(&request).await,
        PermissionOutcome::Selected { .. }
    ));
    assert_eq!(gate.drain()[0]["reason"], "session_grant_matches");
    assert_eq!(interaction.permission_calls.load(Ordering::SeqCst), 0);

    // A fresh session loads an empty set, so the grant no longer applies.
    gate.load_grants(&[]);
    assert!(matches!(
        gate.decide(&request).await,
        PermissionOutcome::Selected { option_id } if option_id == "allow_once"
    ));
    assert_eq!(interaction.permission_calls.load(Ordering::SeqCst), 1);
}

fn acp_turn_metadata() -> AcpTurnMetadata {
    AcpTurnMetadata::resolve(
        Some("turn-acp"),
        3,
        Some(Some("work-item-acp")),
        None,
        None,
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .expect("turn metadata")
}

#[test]
fn acp_assistant_round_carries_native_turn_dimension_keys() {
    let projection = project_updates(&[SessionUpdate::AgentMessageChunk {
        content: ContentBlock::text("ACP-agy-e2e ok"),
    }]);
    let entry = acp_assistant_round_entry(
        "agent-a",
        &projection,
        "end_turn",
        Vec::new(),
        "session-1",
        &acp_turn_metadata(),
    );
    assert_eq!(
        entry.kind,
        crate::types::TranscriptEntryKind::AssistantRound
    );
    assert_eq!(entry.data["driver"], "acp");
    assert_eq!(entry.data["turn_id"], "turn-acp");
    assert_eq!(entry.data["turn_index"], 3);
    assert_eq!(entry.data["work_item_id"], "work-item-acp");
    assert_eq!(entry.data["round_purpose"], "agent_response");
    assert_eq!(entry.data["visibility"], "operator_visible");
    assert!(entry.data["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .any(|block| block["type"] == "text" && block["text"] == "ACP-agy-e2e ok"));
}

#[test]
fn acp_turn_metadata_validates_turn_id_and_work_item_precedence() {
    for (case, missing) in [
        ("none_turn_id", None),
        ("empty_turn_id", Some("")),
        ("blank_turn_id", Some("   ")),
    ] {
        let error = AcpTurnMetadata::resolve(
            missing,
            0,
            None,
            None,
            None,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .expect_err(&format!(
            "case={case}: an unassigned ACP turn must fail fast"
        ));
        assert!(
            error.to_string().contains("current_turn_id"),
            "case={case}: unexpected error: {error}"
        );
    }

    for (case, execution, turn, agent, expected) in [
        (
            "execution_some_wins",
            Some(Some("execution")),
            Some("turn"),
            Some("agent"),
            Some("execution"),
        ),
        (
            "execution_explicit_none_wins",
            Some(None),
            Some("turn"),
            Some("agent"),
            None,
        ),
        (
            "turn_fallback",
            None,
            Some("turn"),
            Some("agent"),
            Some("turn"),
        ),
        ("agent_fallback", None, None, Some("agent"), Some("agent")),
        ("all_none", None, None, None, None),
    ] {
        let actual = AcpTurnMetadata::resolve(
            Some("turn-acp"),
            1,
            execution,
            turn,
            agent,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"))
        .work_item_id;
        assert_eq!(actual.as_deref(), expected, "case={case}");
    }
}

#[tokio::test]
async fn system_prompt_negotiation_uses_handoff_unless_append_capability_declared() {
    let mut config = crate::config::AcpConfigFile::default();
    config.profiles.insert(
        "antigravity".into(),
        crate::config::AcpHarnessProfileConfigFile {
            role: Some("Be concise".into()),
            ..Default::default()
        },
    );

    for (capability, expect_system_prompt) in [
        (Some(json!(false)), false),
        (Some(json!({})), false),
        (Some(json!({"append": false})), false),
        (Some(json!({"append": true})), true),
        (Some(json!({"mode": "append"})), true),
    ] {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        runtime.set_acp_config_for_test(config.clone());
        let peer = install_test_peer_with_system_prompt(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
            capability.clone(),
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);
        turn(&runtime, &exec, "hello").await;

        let expected_sp = expect_system_prompt.then(|| "Be concise".to_string());
        assert_eq!(
            peer.new_session_system_prompts(),
            vec![expected_sp],
            "capability={capability:?}"
        );
        let prompt = &peer.prompts()[0].1;
        assert_eq!(
            prompt.contains("Role expectations:\nBe concise"),
            !expect_system_prompt,
            "capability={capability:?} prompt={prompt:?}"
        );
    }
}

#[tokio::test]
async fn thinking_level_and_mode_flow_into_session_meta_and_rebuild_resident_on_reload() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let make_config = |thinking_level: Option<&str>, mode: Option<&str>| {
        let mut config = crate::config::AcpConfigFile::default();
        config.profiles.insert(
            "antigravity".into(),
            crate::config::AcpHarnessProfileConfigFile {
                thinking_level: thinking_level.map(str::to_owned),
                mode: mode.map(str::to_owned),
                ..Default::default()
            },
        );
        config
    };
    runtime.set_acp_config_for_test(make_config(Some("high"), Some("plan")));
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    turn(&runtime, &exec, "first").await;
    turn(&runtime, &exec, "second").await;
    assert_eq!(
        peer.handshakes(),
        1,
        "unchanged thinking_level and mode should reuse the resident session"
    );
    let meta = peer.session_meta();
    assert_eq!(meta.len(), 1);
    assert_eq!(meta[0].0, "session/new");
    assert_eq!(meta[0].1["_meta.thinkingLevel"], "High");
    assert_eq!(meta[0].1["_meta.mode"], "plan");

    runtime.set_acp_config_for_test(make_config(Some("medium"), Some("plan")));
    turn(&runtime, &exec, "third").await;
    assert_eq!(
        peer.handshakes(),
        2,
        "hot-reloaded thinking_level must rebuild the resident session"
    );
    let meta = peer.session_meta();
    assert_eq!(meta.len(), 2);
    assert_eq!(meta[1].0, "session/resume");
    assert_eq!(meta[1].1["_meta.thinkingLevel"], "Medium");
    assert_eq!(meta[1].1["_meta.mode"], "plan");

    runtime.set_acp_config_for_test(make_config(Some("medium"), Some("review")));
    turn(&runtime, &exec, "fourth").await;
    assert_eq!(
        peer.handshakes(),
        3,
        "hot-reloaded mode must rebuild the resident session"
    );
    let meta = peer.session_meta();
    assert_eq!(meta.len(), 3);
    assert_eq!(meta[2].0, "session/resume");
    assert_eq!(meta[2].1["_meta.thinkingLevel"], "Medium");
    assert_eq!(meta[2].1["_meta.mode"], "review");
}

#[tokio::test]
async fn multimodal_attachments_send_image_blocks_when_supported_and_degrade_safely() {
    use super::super::agent_message_delivery::MaterializedPromptAttachment;
    use base64::Engine as _;

    let (_home, workspace, runtime) = acp_continuity_runtime();
    let inbox = runtime.agent_home().join("media").join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-image-bytes";
    std::fs::write(inbox.join("shot.png"), png_bytes).unwrap();
    std::fs::write(inbox.join("doc.txt"), b"plain doc").unwrap();

    let outside_dir = tempdir().unwrap();
    let outside_secret = outside_dir.path().join("secret.png");
    std::fs::write(&outside_secret, b"TOP_SECRET").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_secret, inbox.join("escape.png")).unwrap();

    let attachments = vec![
        MaterializedPromptAttachment {
            kind: "image".into(),
            relative_path: "media/inbox/shot.png".into(),
            media_type: Some("image/png".into()),
            name: Some("shot.png".into()),
        },
        MaterializedPromptAttachment {
            kind: "file".into(),
            relative_path: "media/inbox/doc.txt".into(),
            media_type: Some("text/plain".into()),
            name: Some("doc.txt".into()),
        },
        MaterializedPromptAttachment {
            kind: "image".into(),
            relative_path: "media/inbox/../../outside.png".into(),
            media_type: Some("image/png".into()),
            name: Some("traversal.png".into()),
        },
        MaterializedPromptAttachment {
            kind: "image".into(),
            relative_path: outside_secret.to_string_lossy().into_owned(),
            media_type: Some("image/png".into()),
            name: Some("abs.png".into()),
        },
        MaterializedPromptAttachment {
            kind: "image".into(),
            relative_path: "media/inbox/escape.png".into(),
            media_type: Some("image/png".into()),
            name: Some("escape.png".into()),
        },
    ];

    // 1. Peer advertises promptCapabilities.image = true
    let peer_with_image = install_test_peer_with_image_cap(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
        0,
        None,
        true,
    )
    .await;
    let exec = execution(workspace.path(), true);
    let meta = acp_turn_metadata();
    runtime
        .run_acp_turn(
            "default",
            "inspect image",
            &attachments,
            &exec,
            &antigravity_binding(),
            &meta,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let blocks = &peer_with_image.prompt_blocks()[0];
    assert_eq!(
        blocks.len(),
        3,
        "expected text + valid image + valid file link, ignoring all forged paths: {blocks:?}"
    );
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    assert_eq!(
        blocks[1]["data"],
        base64::engine::general_purpose::STANDARD.encode(png_bytes)
    );
    assert_eq!(blocks[2]["type"], "resource_link");
    assert_eq!(blocks[2]["name"], "doc.txt");
    assert!(blocks[2]["uri"].as_str().unwrap().starts_with("file://"));

    // 2. Peer does NOT advertise promptCapabilities.image
    let (_home2, workspace2, runtime2) = acp_continuity_runtime();
    let inbox2 = runtime2.agent_home().join("media").join("inbox");
    std::fs::create_dir_all(&inbox2).unwrap();
    std::fs::write(inbox2.join("shot.png"), png_bytes).unwrap();
    let peer_no_image = install_test_peer_with_image_cap(
        &runtime2,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
        0,
        None,
        false,
    )
    .await;
    let exec2 = execution(workspace2.path(), true);
    runtime2
        .run_acp_turn(
            "default",
            "inspect image without cap",
            &[MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: "media/inbox/shot.png".into(),
                media_type: Some("image/png".into()),
                name: Some("shot.png".into()),
            }],
            &exec2,
            &antigravity_binding(),
            &meta,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let blocks2 = &peer_no_image.prompt_blocks()[0];
    assert_eq!(blocks2.len(), 2, "{blocks2:?}");
    assert_eq!(blocks2[0]["type"], "text");
    assert_eq!(blocks2[1]["type"], "resource_link");
    assert_eq!(blocks2[1]["name"], "shot.png");
}

#[test]
fn oversized_acp_image_degrades_to_resource_link_without_failing() {
    use super::super::agent_message_delivery::MaterializedPromptAttachment;

    let home = tempdir().unwrap();
    let inbox = home.path().join("media").join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(inbox.join("small.png"), b"12345").unwrap();
    std::fs::write(inbox.join("big.png"), b"0123456789abcdef").unwrap();

    let caps = holon_acp::protocol::PromptCapabilities {
        image: true,
        ..Default::default()
    };
    let blocks = build_acp_prompt_blocks(
        home.path(),
        "check size budget".into(),
        &[
            MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: "media/inbox/big.png".into(),
                media_type: Some("image/png".into()),
                name: Some("big.png".into()),
            },
            MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: "media/inbox/small.png".into(),
                media_type: Some("image/png".into()),
                name: Some("small.png".into()),
            },
        ],
        &caps,
        8,
        10,
        false,
    );

    assert_eq!(blocks.len(), 3);
    assert!(matches!(&blocks[0], ContentBlock::Text { .. }));
    assert!(
        matches!(&blocks[1], ContentBlock::ResourceLink { name: Some(name), .. } if name == "big.png"),
        "oversized image must degrade to resource_link: {:?}",
        blocks[1]
    );
    assert!(
        matches!(&blocks[2], ContentBlock::Image { mime_type, .. } if mime_type == "image/png"),
        "subsequent within-budget image must still inline: {:?}",
        blocks[2]
    );
}

#[test]
fn bounded_stderr_tail_caps_at_16kib_keeping_trailing_bytes() {
    let tail = BoundedStderrTail::default();
    assert_eq!(tail.snapshot(), None);

    let head = vec![b'a'; 10_000];
    let mid = vec![b'b'; ACP_STDERR_TAIL_MAX_BYTES];
    let end = b"FINAL_STDERR_LINE\n";
    tail.push(&head);
    tail.push(&mid);
    tail.push(end);

    let captured = tail.snapshot().expect("stderr tail");
    assert!(
        captured.len() <= ACP_STDERR_TAIL_MAX_BYTES,
        "captured {} > {}",
        captured.len(),
        ACP_STDERR_TAIL_MAX_BYTES
    );
    assert!(captured.ends_with("FINAL_STDERR_LINE"));
    assert!(!captured.contains('a'), "oldest bytes must be evicted");

    // Single chunk larger than 16 KiB keeps only the trailing 16 KiB.
    let mut oversized = vec![b'X'; ACP_STDERR_TAIL_MAX_BYTES + 128];
    oversized.extend_from_slice(b"TAIL_MARKER");
    tail.push(&oversized);
    let captured = tail.snapshot().expect("oversized stderr tail");
    assert_eq!(captured.len(), ACP_STDERR_TAIL_MAX_BYTES);
    assert!(captured.ends_with("TAIL_MARKER"));

    // Non-auth errors carry single-line sanitized stderr tail through describe_runtime_error;
    // sensitive lines are redacted while trailing diagnostic lines remain visible.
    let non_auth = acp_client_error_with_stderr(
        "antigravity",
        "ACP initialize failed",
        AcpError::Closed,
        Some("booting harness\nAuthorization: Bearer top-secret-token\nboom from stderr".into()),
    );
    let non_auth_desc = crate::runtime_error::describe_runtime_error(&non_auth);
    assert!(
        non_auth_desc.operator_message.contains("boom from stderr"),
        "stderr tail must survive operator_message sanitization: {}",
        non_auth_desc.operator_message
    );
    assert!(
        !non_auth_desc.operator_message.contains("top-secret-token"),
        "sensitive tokens in stderr must be redacted: {}",
        non_auth_desc.operator_message
    );

    let auth = acp_client_error_with_stderr(
        "antigravity",
        "ACP initialize failed",
        AcpError::AuthenticationRequired {
            message: "login required".into(),
            auth_methods: vec!["oauth".into()],
        },
        Some("ignored stderr".into()),
    );
    let auth_desc = crate::runtime_error::describe_runtime_error(&auth);
    assert!(!auth_desc.operator_message.contains("ignored stderr"));
}

#[cfg(unix)]
#[tokio::test]
async fn failing_harness_process_attaches_stderr_tail_to_error() {
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let mut config = crate::config::AcpConfigFile::default();
    config.profiles.insert(
            "antigravity".into(),
            crate::config::AcpHarnessProfileConfigFile {
                program: Some("/bin/sh".into()),
                args: Some(vec![
                    "-c".into(),
                    "echo 'starting harness' >&2; echo 'Authorization: Bearer secret-xyz' >&2; echo 'HARNESS_BOOT_DIAGNOSTIC_ERR' >&2; exit 1".into(),
                    "--".into(),
                ]),
                ..Default::default()
            },
        );
    runtime.set_acp_config_for_test(config);

    let exec = execution(workspace.path(), true);
    let meta = acp_turn_metadata();
    let error = runtime
        .run_acp_turn(
            "default",
            "hello",
            &[],
            &exec,
            &antigravity_binding(),
            &meta,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("failing child process must return error");
    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert!(
        descriptor
            .operator_message
            .contains("HARNESS_BOOT_DIAGNOSTIC_ERR"),
        "expected stderr tail in sanitized operator_message: {}",
        descriptor.operator_message
    );
    assert!(
        !descriptor.operator_message.contains("secret-xyz"),
        "sensitive line in stderr must be redacted: {}",
        descriptor.operator_message
    );
}

#[tokio::test]
async fn configured_idle_retirement_ms_retires_resident_session_at_new_threshold() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let mut config = crate::config::AcpConfigFile::default();
    config.idle_retirement_ms = Some(50);
    runtime.set_acp_config_for_test(config);

    let gates = Arc::new(TestPromptGates::default());
    let peer = install_test_peer_with_gates(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
        0,
        Some(gates.clone()),
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    tokio::time::pause();

    // 1. Complete turn 1 and confirm retirement fires at configured 50ms threshold.
    gates.finish_tool.notify_one();
    gates.finish_prompt.notify_one();
    turn(&runtime, &exec, "first").await;
    assert_eq!(peer.handshakes(), 1);
    assert!(runtime.inner.acp_session.lock().await.is_some());

    tokio::time::advance(Duration::from_millis(60)).await;
    tokio::task::yield_now().await;
    assert!(
        runtime.inner.acp_session.lock().await.is_none(),
        "resident session should retire after configured idle_retirement_ms"
    );

    // 2. Turn 2 resumes the persisted session; increasing idle_retirement_ms while idle
    // reschedules the timer instead of leaving the resident session alive forever.
    gates.finish_tool.notify_one();
    gates.finish_prompt.notify_one();
    turn(&runtime, &exec, "second").await;
    assert_eq!(peer.handshakes(), 2);
    assert_eq!(peer.method_count("session/resume"), 1);

    let mut extended = crate::config::AcpConfigFile::default();
    extended.idle_retirement_ms = Some(200);
    runtime.set_acp_config_for_test(extended);

    tokio::time::advance(Duration::from_millis(60)).await;
    tokio::task::yield_now().await;
    assert!(
        runtime.inner.acp_session.lock().await.is_some(),
        "resident session must remain alive after hot-reloading to a longer threshold"
    );

    tokio::time::advance(Duration::from_millis(160)).await;
    tokio::task::yield_now().await;
    assert!(
        runtime.inner.acp_session.lock().await.is_none(),
        "rescheduled timer must retire resident session once the extended threshold elapses"
    );

    // 3. An active turn holding the session out of the slot must never be retired mid-turn.
    let mut short = crate::config::AcpConfigFile::default();
    short.idle_retirement_ms = Some(50);
    runtime.set_acp_config_for_test(short);
    gates.finish_tool.notify_one();
    gates.finish_prompt.notify_one();
    turn(&runtime, &exec, "third").await;
    assert_eq!(peer.handshakes(), 3);

    let rt = runtime.clone();
    let exec_active = exec.clone();
    let active_turn = tokio::spawn(async move {
        turn(&rt, &exec_active, "fourth-in-flight").await;
    });
    while peer.prompts().len() < 4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        peer.handshakes(),
        3,
        "active turn must reuse the resident session before timer fires"
    );
    tokio::time::advance(Duration::from_millis(100)).await;
    tokio::task::yield_now().await;
    gates.finish_tool.notify_one();
    gates.finish_prompt.notify_one();
    active_turn.await.unwrap();
    assert_eq!(
        peer.handshakes(),
        3,
        "active turn must complete on the same resident session without being retired mid-turn"
    );
    assert!(
        runtime.inner.acp_session.lock().await.is_some(),
        "resident session must be stored back after the active turn settles"
    );
}

#[tokio::test]
async fn profile_log_file_is_forwarded_to_launch_request_and_rebuilds_resident_on_reload() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    let mut config = crate::config::AcpConfigFile::default();
    config.profiles.insert(
        "antigravity".into(),
        crate::config::AcpHarnessProfileConfigFile {
            log_file: Some("/tmp/agy-a.log".into()),
            ..Default::default()
        },
    );
    let resolved = resolve_profile(&config, &antigravity_binding(), &exec).unwrap();
    let (request, _) = launch_request(&resolved, &exec).unwrap();
    assert_eq!(request.log_file.as_deref(), Some("/tmp/agy-a.log"));

    runtime.set_acp_config_for_test(config.clone());
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;

    turn(&runtime, &exec, "first").await;
    turn(&runtime, &exec, "second").await;
    assert_eq!(peer.handshakes(), 1);

    config.profiles.get_mut("antigravity").unwrap().log_file = Some("/tmp/agy-b.log".into());
    runtime.set_acp_config_for_test(config);
    turn(&runtime, &exec, "third").await;
    assert_eq!(
        peer.handshakes(),
        2,
        "hot-reloading log_file must rebuild the resident session"
    );
}

#[test]
fn project_updates_coalesces_consecutive_thought_chunks_and_splits_across_other_blocks() {
    let updates = vec![
        SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::text("step 1; "),
        },
        SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::text("step 2"),
        },
        SessionUpdate::ToolCall {
            tool_call: ToolCall {
                tool_call_id: "t1".into(),
                title: Some("read".into()),
                kind: Some("read".into()),
                status: Some(ToolCallStatus::InProgress),
                ..Default::default()
            },
        },
        SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::text("after "),
        },
        SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::text("tool"),
        },
    ];
    let projection = project_updates(&updates);
    assert_eq!(projection.blocks.len(), 3);
    assert!(
        matches!(&projection.blocks[0], ModelBlock::ReasoningText { text } if text == "step 1; step 2"),
        "unexpected first block: {:?}",
        projection.blocks[0]
    );
    assert!(
        matches!(&projection.blocks[1], ModelBlock::ProviderToolUse { .. }),
        "unexpected middle block: {:?}",
        projection.blocks[1]
    );
    assert!(
        matches!(&projection.blocks[2], ModelBlock::ReasoningText { text } if text == "after tool"),
        "unexpected third block: {:?}",
        projection.blocks[2]
    );
}
