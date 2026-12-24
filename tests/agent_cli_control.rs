//! Integration tests for `holon agent send`, `holon agent invoke`, and `holon agent enqueue`
//! plus their control-plane HTTP routes (`/api/control/agents/{agent_id}/{send-message,invoke,enqueue}`).
mod support;

use anyhow::{Context, Result};
use holon::{
    config::AppConfig,
    host::RuntimeHost,
    http::{router, AppState},
    types::{
        AgentExecutionDriver, AgentExecutionDriverKind, AuthorityClass, ChildAgentWorkspaceMode,
        InvokeAgentRequest, InvokeAgentTarget, MessageBody, MessageKind, MessageOrigin, Priority,
        ENQUEUE_DECLARED_CALLER_AGENT_ID_METADATA_KEY, ENQUEUE_SOURCE_TURN_ID_METADATA_KEY,
        ENQUEUE_SURFACE_CONTROL_PLANE, ENQUEUE_SURFACE_METADATA_KEY, HOLON_CALLER_AGENT_ID_ENV,
        HOLON_CALLER_AGENT_ID_HEADER, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_TASK_ID_ENV, HOLON_CALLER_SOURCE_TURN_ID_ENV,
        HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV, TOOL_ENQUEUE_SUBSYSTEM,
    },
};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Duration;
use support::{spawn_server_with_config, TestConfigBuilder, TestServerHandle};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const A: &str = "peer-a";
const B: &str = "peer-b";
const C: &str = "peer-c";
const CALLERS: [Option<&str>; 3] = [None, Some(A), Some(B)];
const TOKEN: &str = "agent-cli-control-token";

struct Fixture {
    host: RuntimeHost,
    base: String,
    _server: TestServerHandle,
    home: tempfile::TempDir,
    http: Client,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let config = TestConfigBuilder::new()
            .with_control_token(TOKEN)
            .build_retained();
        let (host, base, server) = spawn_server_with_config(config).await?;
        for id in [A, B, C] {
            host.create_named_agent(id, None).await?;
        }
        Ok(Self {
            host,
            base,
            _server: server,
            home: tempfile::tempdir()?,
            http: Client::new(),
        })
    }

    fn command(&self, caller: Option<&str>, authority: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_HTTP_ADDR", self.base.trim_start_matches("http://"))
            .env("HOLON_CONTROL_TOKEN", TOKEN)
            .env("HOLON_AGENT_ID", "default")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .current_dir(self.home.path())
            .kill_on_drop(true)
            .args(args);
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, authority);
        }
        cmd
    }

    async fn cli_json(
        &self,
        caller: Option<&str>,
        authority: &str,
        args: &[&str],
    ) -> Result<Value> {
        let out = self.command(caller, authority, args).output().await?;
        assert!(
            out.status.success(),
            "{args:?}: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    async fn cli_with_stdin(
        &self,
        caller: Option<&str>,
        authority: &str,
        args: &[&str],
        stdin_text: &str,
    ) -> Result<std::process::Output> {
        let mut child = self
            .command(caller, authority, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_text.as_bytes()).await?;
            stdin.shutdown().await?;
        }
        Ok(child.wait_with_output().await?)
    }

    fn request(&self, caller: Option<&str>, method: Method, path: &str) -> RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}/api/{path}", self.base));
        if let Some(id) = caller {
            request = request.header(HOLON_CALLER_AGENT_ID_HEADER, id);
        }
        request
    }
}

#[tokio::test]
async fn agent_send_cli_options_stdin_idempotency_output_modes_and_source_lineage() -> Result<()> {
    let f = Fixture::new().await?;

    // 1. Agent mode (ACP-style: NO HOLON_CALLER_SOURCE_*), default `--from` = caller A,
    // preserves sender caller_agent_id and inherited authority (not Operator).
    let receipt = f
        .cli_json(
            Some(A),
            "runtime_instruction",
            &[
                "agent",
                "send",
                B,
                "hello from peer-a",
                "--correlation-id",
                "corr-1",
                "--idempotency-key",
                "idem-1",
            ],
        )
        .await?;
    assert_eq!(receipt["target_agent_id"], B);
    assert_eq!(receipt["outcome"], "accepted");
    assert_eq!(receipt["idempotent_replay"], false);
    assert_eq!(receipt["correlation_id"], "corr-1");
    let delivery_id = receipt["delivery_id"].as_str().unwrap().to_string();
    let message_id = receipt["message_id"].as_str().unwrap().to_string();

    // Verify the persisted delivery record and target message envelope preserve caller & authority.
    let delivery = f
        .host
        .runtime_db()
        .agent_message_deliveries()
        .latest(&delivery_id)?
        .expect("persisted delivery");
    assert_eq!(delivery.caller.caller_agent_id.as_deref(), Some(A));
    assert_eq!(
        delivery.caller.authority_class,
        AuthorityClass::RuntimeInstruction
    );
    assert_ne!(
        delivery.caller.principal_kind,
        holon::types::AgentMessagePrincipalKind::Operator
    );
    let target_msg = f
        .host
        .runtime_db()
        .messages()
        .recent(Some(B), 50)?
        .into_iter()
        .find(|m| m.id == message_id)
        .expect("target message envelope");
    assert_eq!(
        target_msg.authority_class,
        AuthorityClass::RuntimeInstruction
    );
    assert_eq!(
        target_msg.body,
        MessageBody::Text {
            text: "hello from peer-a".into()
        }
    );

    // 2. Same idempotency key + same content replays idempotently.
    let replay = f
        .cli_json(
            Some(A),
            "runtime_instruction",
            &[
                "agent",
                "send",
                B,
                "hello from peer-a",
                "--correlation-id",
                "corr-1",
                "--idempotency-key",
                "idem-1",
            ],
        )
        .await?;
    assert_eq!(replay["delivery_id"], delivery_id);
    assert_eq!(replay["idempotent_replay"], true);

    // 3. Same idempotency key + different content returns 409 idempotency_conflict.
    let conflict = f
        .request(Some(A), Method::POST, "control/agents/peer-a/send-message")
        .bearer_auth(TOKEN)
        .json(&json!({
            "target_agent_id": B,
            "message": "different body",
            "idempotency_key": "idem-1",
            "authority_class": "runtime_instruction",
        }))
        .send()
        .await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(
        conflict.json::<Value>().await?["code"],
        "idempotency_conflict"
    );

    // 4. --stdin + --output text + HOLON_CALLER_SOURCE_* audit lineage.
    let mut cmd = f.command(
        Some(A),
        "external_evidence",
        &["agent", "send", B, "--stdin", "--output", "text"],
    );
    cmd.env(HOLON_CALLER_SOURCE_TASK_ID_ENV, "task_src_1")
        .env(HOLON_CALLER_SOURCE_TURN_ID_ENV, "turn_src_1")
        .env(HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV, "work_src_1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(b"multiline\nfrom stdin").await?;
        stdin.shutdown().await?;
    }
    let out = child.wait_with_output().await?;
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("accepted message delivery") && stdout.contains(B),
        "unexpected text output: {stdout}"
    );
    let events = f
        .host
        .runtime_db()
        .audit_events()
        .range(Some(A), None, None, true, 50)?;
    let send_audit = events
        .iter()
        .find(|e| e.kind == "control_agent_send_message")
        .expect("control_agent_send_message audit event");
    assert_eq!(
        send_audit.data["invocation_context"]["source_task_id"],
        "task_src_1"
    );
    assert_eq!(
        send_audit.data["invocation_context"]["source_turn_id"],
        "turn_src_1"
    );
    assert_eq!(
        send_audit.data["invocation_context"]["source_work_item_id"],
        "work_src_1"
    );
    assert_eq!(send_audit.data["authority_class"], "external_evidence");

    // 5. Unknown sender or target returns 404.
    let missing_sender = f
        .request(
            None,
            Method::POST,
            "control/agents/no-such-sender/send-message",
        )
        .bearer_auth(TOKEN)
        .json(&json!({"target_agent_id": B, "message": "hi"}))
        .send()
        .await?;
    assert_eq!(missing_sender.status(), StatusCode::NOT_FOUND);

    let missing_target = f
        .request(None, Method::POST, "control/agents/peer-a/send-message")
        .bearer_auth(TOKEN)
        .json(&json!({"target_agent_id": "no-such-target", "message": "hi"}))
        .send()
        .await?;
    assert_eq!(missing_target.status(), StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn agent_invoke_existing_and_new_subagent_and_legacy_rejection() -> Result<()> {
    let f = Fixture::new().await?;

    // 1. Invoke existing agent B from caller A; returned task_id is queryable via `holon task status`.
    let existing = f
        .cli_json(
            Some(A),
            "runtime_instruction",
            &[
                "agent",
                "invoke",
                "--agent",
                B,
                "please review item",
                "--reply-timeout-ms",
                "60000",
            ],
        )
        .await?;
    assert_eq!(existing["agent_id"], B);
    assert_eq!(existing["created"], false);
    let existing_task_id = existing["task_handle"]["task_id"]
        .as_str()
        .expect("task_id")
        .to_string();
    let task_status: Value = f
        .request(
            Some(A),
            Method::GET,
            &format!("agents/{A}/tasks/{existing_task_id}"),
        )
        .bearer_auth(TOKEN)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(task_status["task_id"], existing_task_id);

    // 2. Invoke new native subagent from caller A with --stdin and --output json.
    let new_out = f
        .cli_with_stdin(
            Some(A),
            "runtime_instruction",
            &[
                "agent",
                "invoke",
                "--new-subagent",
                "--stdin",
                "--name",
                "helper-worker",
                "--output",
                "json",
            ],
            "run bounded verification",
        )
        .await?;
    assert!(
        new_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&new_out.stderr)
    );
    let new_receipt: Value = serde_json::from_slice(&new_out.stdout)?;
    assert_eq!(new_receipt["created"], true);
    let new_task_id = new_receipt["task_handle"]["task_id"]
        .as_str()
        .expect("new subagent task_id")
        .to_string();
    let new_task_status: Value = f
        .request(
            Some(A),
            Method::GET,
            &format!("agents/{A}/tasks/{new_task_id}"),
        )
        .bearer_auth(TOKEN)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(new_task_status["task_id"], new_task_id);

    // 3. --output text emits concise human line.
    let text_out = f
        .command(
            Some(A),
            "runtime_instruction",
            &["agent", "invoke", "--agent", B, "ping", "--output", "text"],
        )
        .output()
        .await?;
    assert!(
        text_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&text_out.stdout);
    assert!(
        stdout.contains("invoked agent") && stdout.contains("task_id="),
        "unexpected text output: {stdout}"
    );

    // 4. Reject deprecated legacy preset/visibility/ownership fields at top-level or target-level.
    for payload in [
        json!({
            "preset": "private_child",
            "target": { "kind": "existing_agent", "agent_id": B },
            "initial_message": "hi"
        }),
        json!({
            "target": { "kind": "new_subagent", "visibility": "private" },
            "initial_message": "hi"
        }),
        json!({
            "target": { "kind": "new_subagent", "ownership": "parent_supervised" },
            "initial_message": "hi"
        }),
        json!({
            "profile_preset": "public_named",
            "target": { "kind": "existing_agent", "agent_id": B },
            "initial_message": "hi"
        }),
    ] {
        let resp = f
            .request(Some(A), Method::POST, "control/agents/peer-a/invoke")
            .bearer_auth(TOKEN)
            .json(&payload)
            .send()
            .await?;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "payload={payload}");
        assert_eq!(
            resp.json::<Value>().await?["code"],
            "legacy_agent_invocation_input"
        );
    }

    // 5. Missing caller or missing existing target returns 404.
    let missing_caller = f
        .request(None, Method::POST, "control/agents/missing-parent/invoke")
        .bearer_auth(TOKEN)
        .json(&json!({
            "target": { "kind": "existing_agent", "agent_id": B },
            "initial_message": "hi"
        }))
        .send()
        .await?;
    assert_eq!(missing_caller.status(), StatusCode::NOT_FOUND);

    let missing_target = f
        .request(None, Method::POST, "control/agents/peer-a/invoke")
        .bearer_auth(TOKEN)
        .json(&json!({
            "target": { "kind": "existing_agent", "agent_id": "missing-target" },
            "initial_message": "hi"
        }))
        .send()
        .await?;
    assert_eq!(missing_target.status(), StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn agent_enqueue_self_peer_priorities_authority_cap_and_work_item() -> Result<()> {
    let f = Fixture::new().await?;

    // Give peer-b an active work item so enqueue attaches it.
    let runtime_b = f.host.get_operator_agent(B).await?;
    let work_item = runtime_b
        .create_work_item("active work for enqueue".into(), None, None, vec![])
        .await?;
    runtime_b.pick_work_item(work_item.id.clone()).await?;

    // 1. Agent mode omits --agent -> targets self (B); ExternalEvidence stays ExternalEvidence.
    let mut self_cmd = f.command(
        Some(B),
        "external_evidence",
        &["agent", "enqueue", "self follow-up", "--priority", "normal"],
    );
    self_cmd.env(HOLON_CALLER_SOURCE_TURN_ID_ENV, "turn_b_local");
    let self_out = self_cmd.output().await?;
    assert!(
        self_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&self_out.stderr)
    );
    let res_self: Value = serde_json::from_slice(&self_out.stdout)?;
    assert_eq!(res_self["enqueued"], true);
    assert_eq!(res_self["priority"], "normal");
    assert_eq!(res_self["follow_up_text"], "self follow-up");

    // 2. Operator mode explicit --agent B -> OperatorInstruction is capped by for_self_enqueue() to RuntimeInstruction.
    let res_op = f
        .cli_json(
            None,
            "operator_instruction",
            &[
                "agent",
                "enqueue",
                "operator capped follow-up",
                "--agent",
                B,
                "--priority",
                "interject",
            ],
        )
        .await?;
    assert_eq!(res_op["enqueued"], true);
    assert_eq!(res_op["priority"], "interject");

    // 3. --stdin + --output text + default priority (next)
    let text_out = f
        .cli_with_stdin(
            Some(A),
            "runtime_instruction",
            &[
                "agent", "enqueue", "--stdin", "--agent", B, "--output", "text",
            ],
            "stdin follow-up",
        )
        .await?;
    assert!(
        text_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&text_out.stdout).contains("enqueued follow-up: stdin follow-up")
    );

    // Inspect persisted messages on B to verify InternalFollowup, TOOL_ENQUEUE_SUBSYSTEM, authority cap, and work_item_id.
    let messages = f.host.runtime_db().messages().recent(Some(B), 50)?;
    let find_msg = |needle: &str| {
        messages
            .iter()
            .find(|m| {
                m.body
                    == MessageBody::Text {
                        text: needle.into(),
                    }
            })
            .unwrap_or_else(|| panic!("expected message {needle:?} in {messages:?}"))
    };
    let m_self = find_msg("self follow-up");
    assert_eq!(m_self.kind, MessageKind::InternalFollowup);
    assert_eq!(
        m_self.origin,
        MessageOrigin::System {
            subsystem: TOOL_ENQUEUE_SUBSYSTEM.into()
        }
    );
    assert_eq!(m_self.authority_class, AuthorityClass::ExternalEvidence);
    assert_eq!(m_self.priority, Priority::Normal);
    assert_eq!(m_self.work_item_id.as_deref(), Some(work_item.id.as_str()));
    let self_meta = m_self
        .metadata
        .as_ref()
        .expect("control enqueue metadata on self target");
    assert_eq!(
        self_meta[ENQUEUE_SURFACE_METADATA_KEY],
        ENQUEUE_SURFACE_CONTROL_PLANE
    );
    assert_eq!(self_meta[ENQUEUE_DECLARED_CALLER_AGENT_ID_METADATA_KEY], B);
    assert_eq!(
        self_meta[ENQUEUE_SOURCE_TURN_ID_METADATA_KEY],
        "turn_b_local"
    );
    let self_anchor = holon_context::render::continuation::render_continuation_anchor(
        None,
        m_self,
        None,
        Some(&work_item),
        512,
    )
    .expect("continuation anchor for local CLI control enqueue");
    assert!(
        self_anchor.contains("Control-plane enqueued follow-up:")
            && self_anchor.contains("declared caller: peer-b")
            && self_anchor.contains("declaration only, unverified authorship")
            && self_anchor.contains("declared source_turn_id: turn_b_local"),
        "unexpected local CLI control enqueue prompt:\n{self_anchor}"
    );
    assert!(
        !self_anchor.contains("Self-enqueued follow-up")
            && !self_anchor.contains("generated by you"),
        "control enqueue must never claim self-authorship:\n{self_anchor}"
    );

    let m_op = find_msg("operator capped follow-up");
    assert_eq!(m_op.kind, MessageKind::InternalFollowup);
    assert_eq!(
        m_op.authority_class,
        AuthorityClass::RuntimeInstruction,
        "OperatorInstruction must be capped to RuntimeInstruction via for_self_enqueue()"
    );
    assert_eq!(m_op.priority, Priority::Interject);
    assert_eq!(m_op.work_item_id.as_deref(), Some(work_item.id.as_str()));
    let op_meta = m_op
        .metadata
        .as_ref()
        .expect("control enqueue metadata without caller");
    assert_eq!(
        op_meta[ENQUEUE_SURFACE_METADATA_KEY],
        ENQUEUE_SURFACE_CONTROL_PLANE
    );
    assert!(op_meta
        .get(ENQUEUE_DECLARED_CALLER_AGENT_ID_METADATA_KEY)
        .is_none());
    let op_anchor = holon_context::render::continuation::render_continuation_anchor(
        None,
        m_op,
        None,
        Some(&work_item),
        512,
    )
    .expect("continuation anchor for operator control enqueue");
    assert!(
        op_anchor.contains("Control-plane enqueued follow-up:")
            && op_anchor.contains("no caller agent declared"),
        "unexpected operator control enqueue prompt:\n{op_anchor}"
    );
    assert!(!op_anchor.contains("Self-enqueued follow-up"));
    assert!(!op_anchor.contains("generated by you"));

    let m_stdin = find_msg("stdin follow-up");
    assert_eq!(m_stdin.priority, Priority::Next);
    assert_eq!(m_stdin.authority_class, AuthorityClass::RuntimeInstruction);
    let peer_a_meta = m_stdin
        .metadata
        .as_ref()
        .expect("control enqueue metadata with peer caller A");
    assert_eq!(
        peer_a_meta[ENQUEUE_SURFACE_METADATA_KEY],
        ENQUEUE_SURFACE_CONTROL_PLANE
    );
    assert_eq!(
        peer_a_meta[ENQUEUE_DECLARED_CALLER_AGENT_ID_METADATA_KEY],
        A
    );
    let peer_a_anchor = holon_context::render::continuation::render_continuation_anchor(
        None,
        m_stdin,
        None,
        Some(&work_item),
        512,
    )
    .expect("continuation anchor for peer-a control enqueue");
    assert!(
        peer_a_anchor.contains("Control-plane enqueued follow-up:")
            && peer_a_anchor.contains("declared caller: peer-a")
            && peer_a_anchor.contains("declaration only, unverified authorship"),
        "unexpected peer-a control enqueue prompt:\n{peer_a_anchor}"
    );
    assert!(!peer_a_anchor.contains("Self-enqueued follow-up"));
    assert!(!peer_a_anchor.contains("generated by you"));

    // 4. Operator mode omitting --agent uses configured default agent ("default").
    let _default_runtime = f.host.default_runtime().await?;
    let res_default = f
        .cli_json(
            None,
            "operator_instruction",
            &["agent", "enqueue", "for default"],
        )
        .await?;
    assert_eq!(res_default["enqueued"], true);
    let default_msgs = f.host.runtime_db().messages().recent(Some("default"), 50)?;
    assert!(default_msgs.iter().any(|m| m.body
        == MessageBody::Text {
            text: "for default".into()
        }));

    // 5. Missing target returns 404.
    let missing = f
        .request(None, Method::POST, "control/agents/no-such-agent/enqueue")
        .bearer_auth(TOKEN)
        .json(&json!({"text": "hi"}))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn peer_control_plane_matrix_across_send_invoke_and_enqueue() -> Result<()> {
    let f = Fixture::new().await?;

    // Explicit target B across all three caller contexts: None, caller A, caller B.
    for (idx, caller) in CALLERS.into_iter().enumerate() {
        // 1. CLI + HTTP send-message with explicit sender B -> target C
        let send_cli = f
            .cli_json(
                caller,
                "runtime_instruction",
                &[
                    "agent",
                    "send",
                    C,
                    &format!("matrix send cli {idx}"),
                    "--from",
                    B,
                ],
            )
            .await?;
        assert_eq!(send_cli["target_agent_id"], C);
        assert_eq!(send_cli["outcome"], "accepted");
        let send_delivery = f
            .host
            .runtime_db()
            .agent_message_deliveries()
            .latest(send_cli["delivery_id"].as_str().unwrap())?
            .expect("send delivery");
        assert_eq!(send_delivery.caller.caller_agent_id.as_deref(), Some(B));

        let send_http = f
            .request(caller, Method::POST, "control/agents/peer-b/send-message")
            .bearer_auth(TOKEN)
            .json(&json!({
                "target_agent_id": C,
                "message": format!("matrix send http {idx}"),
                "authority_class": "runtime_instruction",
            }))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(send_http["target_agent_id"], C);
        assert_eq!(send_http["outcome"], "accepted");

        // 2. CLI + HTTP invoke with explicit caller B -> existing agent C
        let invoke_cli = f
            .cli_json(
                caller,
                "runtime_instruction",
                &[
                    "agent",
                    "invoke",
                    "--from",
                    B,
                    "--agent",
                    C,
                    &format!("matrix invoke cli {idx}"),
                ],
            )
            .await?;
        assert_eq!(invoke_cli["agent_id"], C);
        assert!(invoke_cli["task_handle"]["task_id"].as_str().is_some());

        let invoke_http = f
            .request(caller, Method::POST, "control/agents/peer-b/invoke")
            .bearer_auth(TOKEN)
            .json(&json!({
                "target": { "kind": "existing_agent", "agent_id": C },
                "initial_message": format!("matrix invoke http {idx}"),
                "authority_class": "runtime_instruction",
            }))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(invoke_http["agent_id"], C);
        assert!(invoke_http["task_handle"]["task_id"].as_str().is_some());

        // 3. CLI + HTTP enqueue with explicit target B
        let enq_cli_text = format!("matrix enqueue cli {idx}");
        let enq_cli = f
            .cli_json(
                caller,
                "runtime_instruction",
                &["agent", "enqueue", &enq_cli_text, "--agent", B],
            )
            .await?;
        assert_eq!(enq_cli["enqueued"], true);

        let enq_http_text = format!("matrix enqueue http {idx}");
        let enq_http = f
            .request(caller, Method::POST, "control/agents/peer-b/enqueue")
            .bearer_auth(TOKEN)
            .json(&json!({
                "text": &enq_http_text,
                "authority_class": "runtime_instruction",
            }))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(enq_http["enqueued"], true);

        let recent_b = f.host.runtime_db().messages().recent(Some(B), 50)?;
        for text in [&enq_cli_text, &enq_http_text] {
            let msg = recent_b
                .iter()
                .find(|m| m.body == MessageBody::Text { text: text.clone() })
                .unwrap_or_else(|| panic!("expected persisted matrix enqueue message {text:?}"));
            let meta = msg
                .metadata
                .as_ref()
                .expect("control enqueue metadata must be persisted");
            assert_eq!(
                meta[ENQUEUE_SURFACE_METADATA_KEY],
                ENQUEUE_SURFACE_CONTROL_PLANE
            );
            assert_eq!(
                meta.get(ENQUEUE_DECLARED_CALLER_AGENT_ID_METADATA_KEY)
                    .and_then(Value::as_str),
                caller,
                "declared_caller_agent_id mismatch for text={text:?}"
            );
            let anchor = holon_context::render::continuation::render_continuation_anchor(
                None, msg, None, None, 512,
            )
            .expect("continuation anchor");
            assert!(
                anchor.contains("Control-plane enqueued follow-up:"),
                "missing control-plane provenance in anchor for text={text:?}:\n{anchor}"
            );
            assert!(
                !anchor.contains("Self-enqueued follow-up") && !anchor.contains("generated by you"),
                "must never claim self-authorship for text={text:?}:\n{anchor}"
            );
            match caller {
                Some(declared) => assert!(
                    anchor.contains(&format!("declared caller: {declared}")),
                    "missing declared caller {declared} in anchor:\n{anchor}"
                ),
                None => assert!(
                    anchor.contains("no caller agent declared")
                        && !anchor.contains("declared caller:"),
                    "unexpected caller in no-caller anchor:\n{anchor}"
                ),
            }
        }

        // 4. Unauthorized requests fail consistently regardless of declared caller.
        for (path, body) in [
            (
                "control/agents/peer-b/send-message",
                json!({"target_agent_id": C, "message": "unauth"}),
            ),
            (
                "control/agents/peer-b/invoke",
                json!({"target": {"kind": "existing_agent", "agent_id": C}, "initial_message": "unauth"}),
            ),
            ("control/agents/peer-b/enqueue", json!({"text": "unauth"})),
        ] {
            assert_eq!(
                f.request(caller, Method::POST, path)
                    .json(&body)
                    .send()
                    .await?
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }

    Ok(())
}

#[tokio::test]
async fn malformed_caller_context_fails_closed_and_prevents_escalation() -> Result<()> {
    let f = Fixture::new().await?;

    // CLI fail-closed cases across all three commands (even with explicit target/from).
    let cli_cases: &[(&str, &[(&str, &str)])] = &[
        ("missing_authority", &[(HOLON_CALLER_AGENT_ID_ENV, A)]),
        (
            "missing_agent_id",
            &[(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction")],
        ),
        (
            "invalid_agent_id",
            &[
                (HOLON_CALLER_AGENT_ID_ENV, "bad/id"),
                (HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction"),
            ],
        ),
        (
            "invalid_authority",
            &[
                (HOLON_CALLER_AGENT_ID_ENV, A),
                (HOLON_CALLER_AUTHORITY_CLASS_ENV, "super_admin"),
            ],
        ),
        (
            "empty_source_turn",
            &[
                (HOLON_CALLER_AGENT_ID_ENV, A),
                (HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction"),
                (HOLON_CALLER_SOURCE_TURN_ID_ENV, ""),
            ],
        ),
    ];

    for (case, envs) in cli_cases {
        for args in [
            &["agent", "send", C, "hi", "--from", B][..],
            &["agent", "invoke", "--from", B, "--agent", C, "hi"][..],
            &["agent", "enqueue", "hi", "--agent", B][..],
        ] {
            let mut cmd = f.command(None, "", args);
            for (k, v) in *envs {
                cmd.env(k, v);
            }
            let out = cmd.output().await?;
            assert!(
                !out.status.success(),
                "case={case} args={args:?} unexpectedly succeeded: stdout={}",
                String::from_utf8_lossy(&out.stdout)
            );
            assert!(
                out.stdout.is_empty(),
                "case={case} args={args:?} leaked stdout"
            );
        }
    }

    // HTTP fail-closed & anti-escalation cases across all three endpoints.
    for (path, base_body) in [
        (
            "control/agents/peer-b/send-message",
            json!({"target_agent_id": C, "message": "hi"}),
        ),
        (
            "control/agents/peer-b/invoke",
            json!({"target": {"kind": "existing_agent", "agent_id": C}, "initial_message": "hi"}),
        ),
        ("control/agents/peer-b/enqueue", json!({"text": "hi"})),
    ] {
        // Malformed header & repeated header -> 400
        for req in [
            f.request(Some("bad/id"), Method::POST, path),
            f.request(Some(A), Method::POST, path)
                .header(HOLON_CALLER_AGENT_ID_HEADER, B),
        ] {
            assert_eq!(
                req.bearer_auth(TOKEN)
                    .json(&base_body)
                    .send()
                    .await?
                    .status(),
                StatusCode::BAD_REQUEST,
                "path={path}"
            );
        }

        // Authority escalation attempt (body authority_class > invocation_context.inherited_authority_class) -> 400
        let mut escalated = base_body.clone();
        escalated["authority_class"] = json!("operator_instruction");
        escalated["invocation_context"] = json!({
            "caller_agent_id": A,
            "inherited_authority_class": "external_evidence"
        });
        assert_eq!(
            f.request(Some(A), Method::POST, path)
                .bearer_auth(TOKEN)
                .json(&escalated)
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST,
            "escalation must fail closed for {path}"
        );

        // Incomplete invocation_context (missing inherited_authority_class) -> 400 (no operator fallback)
        let mut missing_inherited = base_body.clone();
        missing_inherited["invocation_context"] = json!({
            "caller_agent_id": A
        });
        assert_eq!(
            f.request(Some(A), Method::POST, path)
                .bearer_auth(TOKEN)
                .json(&missing_inherited)
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST,
            "missing inherited_authority_class must fail closed for {path}"
        );

        // Header caller vs invocation_context.caller_agent_id mismatch -> 400
        let mut mismatch = base_body.clone();
        mismatch["invocation_context"] = json!({
            "caller_agent_id": A,
            "inherited_authority_class": "runtime_instruction"
        });
        assert_eq!(
            f.request(Some(B), Method::POST, path)
                .bearer_auth(TOKEN)
                .json(&mismatch)
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST,
            "caller mismatch must fail closed for {path}"
        );
    }

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn acp_active_turn_send_and_invoke_acp_subagent_work_without_source_vars_or_deadlock(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("bin"))?;
    std::fs::create_dir(dir.path().join("workspace"))?;
    std::fs::create_dir(dir.path().join("run"))?;

    let out_dir = dir.path().join("acp-out");
    let probe = dir.path().join("acp-probe.sh");
    std::fs::write(
        &probe,
        "set -eu\n\
         mkdir -p \"$ACP_CLI_OUT_DIR\"\n\
         if [ -f \"$ACP_CLI_OUT_DIR/done\" ]; then exit 0; fi\n\
         env > \"$ACP_CLI_OUT_DIR/env.txt\"\n\
         \"$ACP_HOLON_BIN\" agent send receiver \"hello from active acp turn\" > \"$ACP_CLI_OUT_DIR/send.json\" 2> \"$ACP_CLI_OUT_DIR/send.err\"\n\
         \"$ACP_HOLON_BIN\" agent enqueue \"acp self followup\" --priority normal > \"$ACP_CLI_OUT_DIR/enqueue.json\" 2> \"$ACP_CLI_OUT_DIR/enqueue.err\"\n\
         touch \"$ACP_CLI_OUT_DIR/done\"\n",
    )?;

    std::fs::write(
        dir.path().join("config.json"),
        serde_json::to_vec(&json!({
            "model": {"default": "openai/gpt-5.4", "fallbacks": []},
            "providers": {"openai": {
                "transport": "openai_responses",
                "base_url": "http://127.0.0.1:0/v1",
                "auth": {"source": "none", "kind": "none"}
            }},
            "runtime": {"acp": {"profiles": {"antigravity": {
                "program": "/bin/sh",
                "args": [probe],
                "env": {
                    "ACP_HOLON_BIN": env!("CARGO_BIN_EXE_holon"),
                    "ACP_CLI_OUT_DIR": out_dir
                }
            }}}}
        }))?,
    )?;

    let mut config = AppConfig::load_with_home(Some(dir.path().to_path_buf()))?;
    config.user_home_dir = Some(dir.path().to_path_buf());
    config.workspace_dir = dir.path().join("workspace");
    config.socket_path = dir.path().join("run/holon.sock");
    config.default_agent_id = "fixture-parent".into();
    config.control_token = Some("daemon-secret-token".into());

    let host = RuntimeHost::new(config.clone())?;
    host.create_named_agent("fixture-parent", None).await?;
    host.create_named_agent("receiver", None).await?;
    let listener = tokio::net::UnixListener::bind(&config.socket_path)?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let unix_router = router(AppState::for_unix(host.clone()));
    let server = tokio::spawn(async move {
        let _ = holon::http::serve_unix(listener, unix_router, shutdown_rx).await;
    });

    // Spawn ACP subagent via CLI `holon agent invoke --new-subagent --driver acp` over Unix socket
    // with inherited `runtime_instruction` authority (so we verify authority is preserved, not escalated to Operator).
    let invoke_out = Command::new(env!("CARGO_BIN_EXE_holon"))
        .env_clear()
        .env("HOME", dir.path())
        .env("HOLON_HOME", dir.path())
        .env("HOLON_SOCKET_PATH", &config.socket_path)
        .env("HOLON_CALLER_AGENT_ID", "fixture-parent")
        .env("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction")
        .current_dir(dir.path())
        .kill_on_drop(true)
        .args([
            "agent",
            "invoke",
            "--new-subagent",
            "send message to receiver",
            "--name",
            "acp-sender",
            "--driver",
            "acp",
            "--acp-profile",
            "antigravity",
        ])
        .output()
        .await?;
    assert!(
        invoke_out.status.success(),
        "invoke --driver acp failed: {}",
        String::from_utf8_lossy(&invoke_out.stderr)
    );
    let invoked: Value = serde_json::from_slice(&invoke_out.stdout).with_context(|| {
        format!(
            "parsing invoke stdout={:?}",
            String::from_utf8_lossy(&invoke_out.stdout)
        )
    })?;
    assert_eq!(invoked["created"], true);
    let child_id = invoked["agent_id"].as_str().unwrap().to_string();
    let task_id = invoked["task_handle"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Verify task_id is immediately queryable via `holon task status`.
    let status_out = Command::new(env!("CARGO_BIN_EXE_holon"))
        .env_clear()
        .env("HOME", dir.path())
        .env("HOLON_HOME", dir.path())
        .env("HOLON_SOCKET_PATH", &config.socket_path)
        .env("HOLON_CALLER_AGENT_ID", "fixture-parent")
        .env("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction")
        .current_dir(dir.path())
        .kill_on_drop(true)
        .args(["task", "status", &task_id])
        .output()
        .await?;
    assert!(
        status_out.status.success(),
        "task status failed: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let task_status: Value = serde_json::from_slice(&status_out.stdout).with_context(|| {
        format!(
            "parsing task status stdout={:?}",
            String::from_utf8_lossy(&status_out.stdout)
        )
    })?;
    assert_eq!(task_status["task_id"], task_id);

    // Wait for the running ACP harness to execute `holon agent send` & `holon agent enqueue` mid-turn without deadlock.
    let done_marker = out_dir.join("done");
    let finished = tokio::time::timeout(Duration::from_secs(30), async {
        while !done_marker.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;

    let _ = shutdown_tx.send(true);
    let _ = server.await;
    host.shutdown().await?;

    finished.context("ACP probe timed out (possible deadlock during active ACP turn)")?;

    let env_map: std::collections::BTreeMap<String, String> =
        std::fs::read_to_string(out_dir.join("env.txt"))?
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
    assert_eq!(
        env_map.get("HOLON_CALLER_AGENT_ID").map(String::as_str),
        Some(child_id.as_str())
    );
    assert_eq!(
        env_map
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("runtime_instruction")
    );
    assert!(!env_map.contains_key("HOLON_CALLER_SOURCE_TURN_ID"));
    assert!(!env_map.contains_key("HOLON_CALLER_SOURCE_TASK_ID"));

    let send_raw = std::fs::read_to_string(out_dir.join("send.json"))?;
    let send_err = std::fs::read_to_string(out_dir.join("send.err")).unwrap_or_default();
    let send_receipt: Value = serde_json::from_str(&send_raw)
        .with_context(|| format!("parsing send.json={send_raw:?} stderr={send_err:?}"))?;
    assert_eq!(send_receipt["target_agent_id"], "receiver");
    assert_eq!(send_receipt["outcome"], "accepted");
    let delivery_id = send_receipt["delivery_id"].as_str().unwrap();

    // Verify receiver got the message with caller = child_id and inherited authority = RuntimeInstruction (NOT Operator!).
    let delivery = host
        .runtime_db()
        .agent_message_deliveries()
        .latest(delivery_id)?
        .expect("persisted delivery from ACP subagent");
    assert_eq!(
        delivery.caller.caller_agent_id.as_deref(),
        Some(child_id.as_str())
    );
    assert_eq!(
        delivery.caller.authority_class,
        AuthorityClass::RuntimeInstruction
    );
    assert_ne!(
        delivery.caller.principal_kind,
        holon::types::AgentMessagePrincipalKind::Operator
    );

    let enqueue_raw = std::fs::read_to_string(out_dir.join("enqueue.json"))?;
    let enqueue_err = std::fs::read_to_string(out_dir.join("enqueue.err")).unwrap_or_default();
    let enqueue_receipt: Value = serde_json::from_str(&enqueue_raw)
        .with_context(|| format!("parsing enqueue.json={enqueue_raw:?} stderr={enqueue_err:?}"))?;
    assert_eq!(enqueue_receipt["enqueued"], true);
    assert_eq!(enqueue_receipt["priority"], "normal");

    // Keep unused imports clean on unix/non-unix.
    let _ = (
        AgentExecutionDriver::default(),
        AgentExecutionDriverKind::Acp,
        ChildAgentWorkspaceMode::Inherit,
        InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                agent_id: child_id,
                reply_timeout_ms: None,
            },
            message: String::new(),
            authority_class: AuthorityClass::RuntimeInstruction,
        },
    );

    Ok(())
}

#[tokio::test]
async fn agent_promote_cli_roundtrip_name_caller_matrix_and_replay() -> Result<()> {
    let f = Fixture::new().await?;

    // Helper to spawn a real subagent under `parent` via `holon agent invoke --new-subagent`
    // and wait until its invocation task and result settlement are complete and idle.
    let spawn_settled_subagent = |parent: &'static str, name: &'static str| {
        let f = &f;
        async move {
            let out = f
                .command(
                    Some(parent),
                    "runtime_instruction",
                    &[
                        "agent",
                        "invoke",
                        "--new-subagent",
                        "--name",
                        name,
                        "--output",
                        "json",
                        "finish quick task",
                    ],
                )
                .output()
                .await?;
            assert!(
                out.status.success(),
                "invoke failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let receipt: Value = serde_json::from_slice(&out.stdout)?;
            let child_id = receipt["agent_id"]
                .as_str()
                .expect("child agent_id")
                .to_owned();
            let task_id = receipt["task_handle"]["task_id"]
                .as_str()
                .expect("task_id")
                .to_owned();

            // Wait for invocation task completion, settlement, and child idle state.
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
            loop {
                let task_done = f
                    .host
                    .runtime_db()
                    .tasks()
                    .latest(&task_id)?
                    .is_some_and(|t| {
                        matches!(
                            t.status,
                            holon::types::TaskStatus::Completed
                                | holon::types::TaskStatus::Failed
                                | holon::types::TaskStatus::Cancelled
                        )
                    });
                let child_idle = f
                    .host
                    .runtime_db()
                    .agent_states()
                    .latest(&child_id)?
                    .is_some_and(|s| {
                        matches!(
                            s.status,
                            holon::types::AgentStatus::AwakeIdle
                                | holon::types::AgentStatus::Asleep
                                | holon::types::AgentStatus::Stopped
                        ) && s.current_run_id.is_none()
                    });
                let parent_idle = f
                    .host
                    .runtime_db()
                    .agent_states()
                    .latest(parent)?
                    .is_some_and(|s| {
                        matches!(
                            s.status,
                            holon::types::AgentStatus::AwakeIdle
                                | holon::types::AgentStatus::Asleep
                                | holon::types::AgentStatus::Stopped
                        ) && s.current_run_id.is_none()
                    });
                if task_done && child_idle && parent_idle {
                    let conn = f.host.runtime_db().connection()?;
                    let pending_settlements: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM task_result_settlements s
                         JOIN tasks t ON t.task_id = s.task_id
                         WHERE t.child_agent_id = ?1 AND s.state != 'settled'",
                        [&child_id],
                        |row| row.get(0),
                    )?;
                    let pending_queue: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM queue_entries
                         WHERE agent_id = ?1 AND status IN ('queued','dequeued','interrupted')",
                        [&child_id],
                        |row| row.get(0),
                    )?;
                    if pending_settlements == 0 && pending_queue == 0 {
                        break;
                    }
                }
                if tokio::time::Instant::now() >= deadline {
                    let task = f.host.runtime_db().tasks().latest(&task_id)?;
                    let c_state = f.host.runtime_db().agent_states().latest(&child_id)?;
                    let p_state = f.host.runtime_db().agent_states().latest(parent)?;
                    panic!(
                        "timed out waiting for subagent {child_id} / task {task_id} to settle: \
                         task={task:?} child_state={c_state:?} parent_state={p_state:?}"
                    );
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Ok::<String, anyhow::Error>(child_id)
        }
    };

    // 1. Promote WITHOUT --name under no caller declaration -> keeps original display name.
    let child1 = spawn_settled_subagent(A, "Keep My Name").await?;
    let out1 = f
        .command(None, "operator_instruction", &["agent", "promote", &child1])
        .output()
        .await?;
    assert!(
        out1.status.success(),
        "promote without --name failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let body1: Value = serde_json::from_slice(&out1.stdout)?;
    assert_eq!(body1["ok"], true);
    assert_eq!(body1["promoted"], true);
    assert_eq!(body1["already_promoted"], false);
    assert_eq!(body1["detail"]["identity"]["agent_id"], child1);
    assert_eq!(body1["detail"]["identity"]["incarnation"], 1);
    assert_eq!(body1["detail"]["identity"]["name"], "Keep My Name");

    // Rename then replay promote -> already_promoted=true and later name is NOT overwritten!
    let rename_out = f
        .command(
            None,
            "operator_instruction",
            &["agent", "rename", &child1, "--name", "Renamed After"],
        )
        .output()
        .await?;
    assert!(
        rename_out.status.success(),
        "rename failed: {}",
        String::from_utf8_lossy(&rename_out.stderr)
    );
    let replay_out = f
        .command(
            Some(A),
            "runtime_instruction",
            &[
                "agent",
                "promote",
                &child1,
                "--name",
                "Should Not Overwrite",
            ],
        )
        .output()
        .await?;
    assert!(
        replay_out.status.success(),
        "replay promote failed: {}",
        String::from_utf8_lossy(&replay_out.stderr)
    );
    let replay_body: Value = serde_json::from_slice(&replay_out.stdout)?;
    assert_eq!(replay_body["promoted"], false);
    assert_eq!(replay_body["already_promoted"], true);
    assert_eq!(replay_body["detail"]["identity"]["name"], "Renamed After");

    // 2. Promote WITH --name under declared caller B (self) -> updates display name only.
    let child2 = spawn_settled_subagent(B, "Initial Two").await?;
    let out2 = f
        .command(
            Some(&child2),
            "runtime_instruction",
            &["agent", "promote", &child2, "--name", "Standalone Two"],
        )
        .output()
        .await?;
    assert!(
        out2.status.success(),
        "promote with --name failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let body2: Value = serde_json::from_slice(&out2.stdout)?;
    assert_eq!(body2["promoted"], true);
    assert_eq!(body2["detail"]["identity"]["agent_id"], child2);
    assert_eq!(body2["detail"]["identity"]["incarnation"], 1);
    assert_eq!(body2["detail"]["identity"]["name"], "Standalone Two");

    // 3. Malformed caller env fails closed before sending request.
    let mut bad_cmd = f.command(None, "operator_instruction", &["agent", "promote", &child2]);
    bad_cmd.env(HOLON_CALLER_AGENT_ID_ENV, "bad caller id");
    bad_cmd.env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
    let bad_out = bad_cmd.output().await?;
    assert!(!bad_out.status.success());

    // 4. Ordinary independent agent is rejected.
    let ord_out = f
        .command(None, "operator_instruction", &["agent", "promote", A])
        .output()
        .await?;
    assert!(!ord_out.status.success());

    // 5. CLI delete routing after promotion (#5534 + #5572):
    //    - Explicit shared safe cleanup (--expected-incarnation 1) rejects the promoted agent.
    //    - Plain `holon agent delete <promoted_id> --yes --json` routes to independent
    //      operator delete (not supervised safe cleanup) and succeeds.
    let safe_cleanup_out = f
        .command(
            None,
            "operator_instruction",
            &[
                "agent",
                "delete",
                &child2,
                "--yes",
                "--expected-incarnation",
                "1",
                "--json",
            ],
        )
        .output()
        .await?;
    assert!(
        !safe_cleanup_out.status.success(),
        "explicit shared safe cleanup must reject promoted independent agent: stdout={} stderr={}",
        String::from_utf8_lossy(&safe_cleanup_out.stdout),
        String::from_utf8_lossy(&safe_cleanup_out.stderr),
    );

    let delete_out = f
        .command(
            None,
            "operator_instruction",
            &["agent", "delete", &child2, "--yes", "--json"],
        )
        .output()
        .await?;
    assert!(
        delete_out.status.success(),
        "plain `holon agent delete` on promoted agent must route to independent operator delete: {}",
        String::from_utf8_lossy(&delete_out.stderr),
    );
    let delete_body: Value = serde_json::from_slice(&delete_out.stdout)?;
    assert_eq!(delete_body["ok"], true);
    assert_eq!(delete_body["identity"]["agent_id"], child2);
    assert_eq!(delete_body["identity"]["status"], "deleting");
    assert_eq!(delete_body["job"]["mode"], "delete");

    Ok(())
}

#[tokio::test]
async fn agent_send_and_invoke_require_explicit_from_outside_agent_mode() -> Result<()> {
    let f = Fixture::new().await?;
    // Activate default agent so we prove neither command silently falls back to it.
    let _default_runtime = f.host.default_runtime().await?;

    let default_msgs_before = f
        .host
        .runtime_db()
        .messages()
        .recent(Some("default"), 50)?
        .len();
    let peer_b_msgs_before = f.host.runtime_db().messages().recent(Some(B), 50)?.len();
    let default_tasks_before = f
        .host
        .runtime_db()
        .tasks()
        .latest_for_agent("default", 50)?
        .len();
    let agents_before = f.host.list_agents().await?.len();

    for (label, args) in [
        ("send_peer", &["agent", "send", B, "hi"][..]),
        ("send_default", &["agent", "send", "default", "hi"][..]),
        (
            "invoke_existing",
            &["agent", "invoke", "--agent", B, "hi"][..],
        ),
        (
            "invoke_new_subagent",
            &["agent", "invoke", "--new-subagent", "hi"][..],
        ),
    ] {
        let out = f.command(None, "", args).output().await?;
        assert_eq!(
            out.status.code(),
            Some(2),
            "case={label} expected exit code 2, got {:?}; stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(
            out.stdout.is_empty(),
            "case={label} leaked stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--from")
                && stderr.contains("holon prompt")
                && stderr.contains(HOLON_CALLER_AGENT_ID_ENV),
            "case={label} stderr missing guidance: {stderr}"
        );
    }

    // Zero side effects on default or target agents.
    assert_eq!(
        f.host
            .runtime_db()
            .messages()
            .recent(Some("default"), 50)?
            .len(),
        default_msgs_before
    );
    assert_eq!(
        f.host.runtime_db().messages().recent(Some(B), 50)?.len(),
        peer_b_msgs_before
    );
    assert_eq!(
        f.host
            .runtime_db()
            .tasks()
            .latest_for_agent("default", 50)?
            .len(),
        default_tasks_before
    );
    assert_eq!(f.host.list_agents().await?.len(), agents_before);

    // Explicit --from works outside agent mode for both send and invoke.
    let send_ok = f
        .cli_json(
            None,
            "",
            &["agent", "send", B, "explicit sender", "--from", A],
        )
        .await?;
    assert_eq!(send_ok["target_agent_id"], B);
    assert_eq!(send_ok["outcome"], "accepted");
    let send_delivery = f
        .host
        .runtime_db()
        .agent_message_deliveries()
        .latest(send_ok["delivery_id"].as_str().unwrap())?
        .expect("delivery");
    assert_eq!(send_delivery.caller.caller_agent_id.as_deref(), Some(A));

    let invoke_ok = f
        .cli_json(
            None,
            "",
            &[
                "agent",
                "invoke",
                "--agent",
                B,
                "explicit caller invoke",
                "--from",
                A,
            ],
        )
        .await?;
    assert_eq!(invoke_ok["agent_id"], B);
    assert!(invoke_ok["task_handle"]["task_id"].as_str().is_some());

    Ok(())
}
