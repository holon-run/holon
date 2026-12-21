mod support;

use anyhow::Result;
use holon::{
    client::{http_dto::SlimAgentDto, LocalClient, LocalHttpError},
    config::ControlAuthMode,
    tail::{observe, TailOptions},
    types::{
        brief_created_event_for, AuditEvent, AuthorityClass, BriefKind, BriefRecord,
        ContinuationTriggerKind, MessageBody, MessageEnvelope, MessageKind, MessageOrigin,
        Priority, TranscriptEntry, TranscriptEntryKind, TurnRecord, TurnTriggerSummary,
    },
};
use serde_json::{json, Value};
use tokio::time::{sleep, Duration, Instant};

// Real server bootstraps perform synchronous host/DB work. Serialize these
// fixtures so deadline assertions measure observation, not competing setup.
static REAL_SERVER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_private_agent_supports_conversation_brief_and_status_reads() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let test_config = support::TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token("private-read-token")
        .build();
    let (host, base, server) =
        support::spawn_server_with_config(test_config.config().clone()).await?;
    seed(&host)?;
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "UPDATE agent_identities SET visibility = 'private' WHERE agent_id = 'default'",
            [],
        )?;
        Ok(())
    })?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    for token in [None, Some("wrong-token"), Some("private-read-token")] {
        let expected = if token == Some("private-read-token") {
            reqwest::StatusCode::OK
        } else {
            reqwest::StatusCode::UNAUTHORIZED
        };
        for path in [
            "/api/agents/default",
            "/api/agents/default/status",
            "/api/agents/default/briefs",
            "/api/agents/default/briefs/legacy-brief",
            "/api/agents/default/conversation",
            "/api/agents/default/turns/active/activities",
            "/api/agents/default/conversation/stream",
        ] {
            let mut request = http.get(format!("{base}{path}"));
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            assert_eq!(
                request.send().await?.status(),
                expected,
                "GET {path}, token={token:?}"
            );
        }
        for (path, body) in [
            (
                "/api/agents/default/briefs:batchGet",
                json!({"brief_ids": ["legacy-brief"]}),
            ),
            (
                "/api/agents/default/conversation/locate",
                json!({"source_ref": "message:input", "limit": 1}),
            ),
        ] {
            let mut request = http.post(format!("{base}{path}")).json(&body);
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            let response = request.send().await?;
            assert_eq!(response.status(), expected, "POST {path}, token={token:?}");
            if expected == reqwest::StatusCode::OK && path.ends_with("/locate") {
                assert_eq!(response.json::<Value>().await?["status"], "located");
            }
        }
    }
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "private-read-token")?;
    assert_eq!(
        client.get_agent_compact("default").await?.agent.id,
        "default"
    );
    // #5336: the status route is checked through the compact detail level;
    // the deprecated full read model is covered by the deprecation tests.
    assert_eq!(
        client.agent_status_compact("default").await?.agent.id,
        "default"
    );
    assert_eq!(client.agent_briefs("default", 20).await?.len(), 1);
    assert_eq!(
        client.agent_brief("default", "legacy-brief").await?.text,
        "canonical brief body"
    );
    let batch = client
        .agent_briefs_batch_get("default", vec!["legacy-brief".into()])
        .await?;
    assert_eq!(batch.briefs.len(), 1);
    let mut output = Vec::new();
    observe(&client, "default", &options(), &mut output).await?;
    let lines = records(&output);
    assert!(lines
        .iter()
        .any(|line| line["text"] == "persisted progress before final"));
    let cursor = lines.last().unwrap()["cursor"].as_str().unwrap().to_owned();
    append_progress(&host, "late-private", "private child progress")?;
    let mut follow = options();
    follow.follow = true;
    follow.cursor = Some(cursor);
    follow.timeout_ms = 500;
    output.clear();
    observe(&client, "default", &follow, &mut output).await?;
    assert!(records(&output)
        .iter()
        .any(|line| line["text"] == "private child progress"));
    server.abort();
    host.shutdown().await?;
    Ok(())
}

fn options() -> TailOptions {
    TailOptions {
        limit: 20,
        include_progress: true,
        follow: false,
        cursor: None,
        timeout_ms: 2000,
        max_events: 100,
        max_bytes: 65536,
    }
}

fn records(output: &[u8]) -> Vec<Value> {
    std::str::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

const COMPACT_OBSERVER_PATH: &str = "/api/agents/default?detail=compact";

#[derive(Clone, Copy)]
struct ObserverReadRetry {
    budget: Duration,
    backoff: Duration,
}

const OBSERVER_READ_RETRY: ObserverReadRetry = ObserverReadRetry {
    budget: Duration::from_secs(3),
    backoff: Duration::from_millis(20),
};

/// Only HTTP 503 with `retryable=true` and code `runtime_db_busy` on the
/// target compact GET is a transient observer publication window.
fn is_retryable_compact_busy(error: &anyhow::Error) -> bool {
    error.downcast_ref::<LocalHttpError>().is_some_and(|http| {
        http.path == COMPACT_OBSERVER_PATH
            && http.status_code == 503
            && http.code.as_deref() == Some("runtime_db_busy")
            && http.retryable == Some(true)
    })
}

/// Sleep one retry backoff before another read. Returns false once the shared
/// deadline is reached or the backoff would cross it, so callers return the
/// last busy error instead of issuing another request.
async fn wait_before_retry(deadline: Instant, backoff: Duration) -> bool {
    if Instant::now() + backoff >= deadline {
        return false;
    }
    sleep(backoff).await;
    Instant::now() < deadline
}

/// Bounded readiness read for the compact observer endpoint. Only retryable
/// `runtime_db_busy` 503 responses on the compact GET are retried; other
/// endpoints, error codes, statuses, or `retryable=false` fail immediately.
async fn get_observer_read_ready_until(
    client: &LocalClient,
    deadline: Instant,
    backoff: Duration,
    phase: &str,
) -> Result<SlimAgentDto> {
    let started = Instant::now();
    let mut attempts = 0usize;
    let mut last_busy: Option<anyhow::Error> = None;
    loop {
        attempts += 1;
        match tokio::time::timeout_at(deadline, client.get_agent_compact("default")).await {
            Ok(Ok(compact)) => {
                eprintln!(
                    "[{phase}] observer compact read succeeded after {attempts} attempt(s) in {:?}",
                    started.elapsed()
                );
                return Ok(compact);
            }
            Ok(Err(error)) if is_retryable_compact_busy(&error) => {
                last_busy = Some(error);
                if !wait_before_retry(deadline, backoff).await {
                    return Err(last_busy.take().expect("last busy error recorded"));
                }
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => match last_busy.take() {
                Some(error) => return Err(error),
                None => anyhow::bail!(
                    "{phase} compact observer read timed out after {attempts} attempt(s) in {:?}",
                    started.elapsed()
                ),
            },
        }
    }
}

async fn get_observer_read_ready(
    client: &LocalClient,
    retry: ObserverReadRetry,
    phase: &str,
) -> Result<SlimAgentDto> {
    get_observer_read_ready_until(client, Instant::now() + retry.budget, retry.backoff, phase).await
}

/// Bounded compact readiness read before a read-only tail observation, plus
/// a bounded retry if the observation's own first compact read still lands
/// inside the same retryable `runtime_db_busy` window. The observation keeps
/// its own timeout and assertions; only the target compact GET retries. The
/// deadline is shared across the pre-read and every observation retry, and is
/// rechecked after each backoff before another observation is started.
async fn observe_when_observer_ready(
    client: &LocalClient,
    options: &TailOptions,
    output: &mut Vec<u8>,
    retry: ObserverReadRetry,
    phase: &str,
) -> Result<SlimAgentDto> {
    let started = Instant::now();
    let deadline = started + retry.budget;
    let compact = get_observer_read_ready_until(client, deadline, retry.backoff, phase).await?;
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        output.clear();
        match observe(client, "default", options, output).await {
            Ok(()) => {
                eprintln!(
                    "[{phase}] tail observation succeeded after {attempts} attempt(s) in {:?}",
                    started.elapsed()
                );
                return Ok(compact);
            }
            Err(error) if is_retryable_compact_busy(&error) => {
                eprintln!(
                    "[{phase}] tail observation attempt {attempts} hit retryable compact observer busy in {:?}; backoff",
                    started.elapsed()
                );
                if !wait_before_retry(deadline, retry.backoff).await {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn append_progress(host: &holon::host::RuntimeHost, id: &str, text: &str) -> Result<()> {
    let storage = host.agent_storage("default")?;
    let mut entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        Some("input".into()),
        json!({
            "turn_id":"active",
            "blocks":[
                {"type":"thinking","thinking":"private reasoning"},
                {"type":"tool_use","name":"PrivateTool","input":{"private":"tool args"}},
                {"type":"text","text":text},
            ],
        }),
    );
    entry.id = id.into();
    storage.append_transcript_entry(&entry)?;
    storage.append_event(&AuditEvent::legacy(
        "tail_test_progress",
        json!({"turn_id":"active","transcript_id":id}),
    ))?;
    Ok(())
}

fn seed(host: &holon::host::RuntimeHost) -> Result<()> {
    let storage = host.agent_storage("default")?;
    let mut input = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "private operator prompt".into(),
        },
    );
    input.id = "input".into();
    storage.append_message(&input)?;
    let mut turn = TurnRecord::new("default", "active", 1);
    turn.input_message_ids = vec![input.id.clone()];
    turn.trigger = Some(TurnTriggerSummary {
        message_id: Some(input.id),
        kind: MessageKind::OperatorPrompt,
        origin: MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        authority_class: AuthorityClass::OperatorInstruction,
        priority: Priority::Normal,
        trigger_kind: Some(ContinuationTriggerKind::OperatorInput),
        task_id: None,
    });
    storage.append_turn(&turn)?;
    append_progress(host, "round-one", "persisted progress before final")?;
    let mut brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "canonical brief body",
        None,
        None,
    );
    brief.id = "legacy-brief".into();
    storage.append_brief_with_created_event(&brief, &brief_created_event_for(&brief)?)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tail_reads_persisted_progress_before_final_without_waking_or_claiming() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "test-token")?;
    let before = client.get_agent_compact("default").await?;
    let briefs_before = client.agent_briefs("default", 20).await?;
    let mut output = Vec::new();
    observe(&client, "default", &options(), &mut output).await?;
    let lines = records(&output);
    assert!(lines
        .iter()
        .any(|record| record["text"] == "persisted progress before final"));
    assert!(lines
        .iter()
        .any(|record| record["text"] == "canonical brief body"));
    assert!(lines
        .iter()
        .any(|record| record["execution"]["kind"] == "active"));
    assert_eq!(lines.last().unwrap()["stop_reason"], "snapshot");
    let text = String::from_utf8(output)?;
    for forbidden in [
        "private reasoning",
        "private operator prompt",
        "tool args",
        "PrivateTool",
    ] {
        assert!(!text.contains(forbidden), "output leaked {forbidden}");
    }
    let after = client.get_agent_compact("default").await?;
    assert_eq!(before.agent.current_run_id, after.agent.current_run_id);
    assert_eq!(before.agent.pending, after.agent.pending);
    assert_eq!(before.agent.turn_index, after.agent.turn_index);
    assert_eq!(briefs_before, client.agent_briefs("default", 20).await?);
    assert!(host
        .runtime_db()
        .turn_records()
        .by_id(Some("default"), "active")?
        .unwrap()
        .terminal
        .is_none());
    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tail_resumes_conversation_cursor_and_observes_late_progress() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "test-token")?;
    let mut output = Vec::new();
    observe(&client, "default", &options(), &mut output).await?;
    let lines = records(&output);
    let cursor = lines.last().unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_string();
    append_progress(&host, "round-two", "late progress")?;
    let mut resume = options();
    resume.follow = true;
    resume.cursor = Some(cursor.clone());
    resume.timeout_ms = 500;
    output.clear();
    observe(&client, "default", &resume, &mut output).await?;
    let lines = records(&output);
    assert!(lines.iter().any(|record| record["text"] == "late progress"));
    let end = lines.last().unwrap();
    assert_eq!(end["stop_reason"], "timeout");
    assert_ne!(end["cursor"], cursor);
    assert!(end["reset_reason"].is_null());
    // Canonical activity upserts may revisit old identity/revision pairs;
    // observation consumers can replace them, never infer task membership.
    for line in &lines {
        assert_eq!(line["scope"], "agent");
        assert_eq!(line["agent_id"], "default");
        assert!(line.get("task_id").is_none());
    }
    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tail_budget_retains_checkpoint_and_output_is_serialized_byte_bounded() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "test-token")?;
    let snapshot: Value = client
        .get_json("/agents/default/conversation?limit=20")
        .await?;
    let cursor = snapshot["snapshot_cursor"].as_str().unwrap().to_string();
    append_progress(&host, "large-round", &"界".repeat(3000))?;
    let mut follow = options();
    follow.follow = true;
    follow.cursor = Some(cursor.clone());
    follow.max_bytes = 4096;
    let mut output = Vec::new();
    observe(&client, "default", &follow, &mut output).await?;
    let lines = records(&output);
    let end = lines.last().unwrap();
    assert_eq!(end["stop_reason"], "budget");
    assert_eq!(end["cursor"], cursor);
    assert_eq!(end["record_count"], 0);
    assert!(output.len() <= follow.max_bytes);
    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tail_deadline_covers_slow_bootstrap_without_prompting() -> Result<()> {
    let app = axum::Router::new().route(
        "/api/handshake",
        axum::routing::get(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            axum::Json(json!({"capabilities":["agents.conversation-read.v1"]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = LocalClient::remote(
        support::test_config(),
        format!("http://{address}"),
        "test-token",
    )?;
    let mut follow = options();
    follow.follow = true;
    follow.timeout_ms = 50;
    let mut output = Vec::new();
    let start = Instant::now();
    observe(&client, "default", &follow, &mut output).await?;
    assert!(start.elapsed() < Duration::from_secs(1));
    let lines = records(&output);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["stop_reason"], "timeout");
    assert!(lines[0]["runtime_status"].is_null());
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_capability_fails_without_falling_back_to_trace() -> Result<()> {
    let app = axum::Router::new().route(
        "/api/handshake",
        axum::routing::get(|| async { axum::Json(json!({"capabilities":[]})) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = LocalClient::remote(
        support::test_config(),
        format!("http://{address}"),
        "test-token",
    )?;
    let mut output = Vec::new();
    let error = observe(&client, "default", &options(), &mut output)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("agents.conversation-read.v1"));
    assert_eq!(records(&output)[0]["stop_reason"], "error");
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retention_reset_on_stream_attachment_is_an_explicit_receipt() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "test-token")?;
    let snapshot: Value = client
        .get_json("/agents/default/conversation?limit=20")
        .await?;
    append_progress(&host, "round-two", "new progress")?;
    append_progress(&host, "round-three", "more progress")?;
    let head = host
        .runtime_db()
        .audit_events()
        .max_event_seq(Some("default"))?;
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO audit_event_retention_watermarks (scope_key, oldest_retained_seq)
             VALUES ('agent:default', ?1)",
            [i64::try_from(head)?],
        )?;
        Ok(())
    })?;
    let mut follow = options();
    follow.follow = true;
    follow.cursor = Some(snapshot["snapshot_cursor"].as_str().unwrap().into());
    let mut output = Vec::new();
    observe(&client, "default", &follow, &mut output).await?;
    let lines = records(&output);
    let end = lines.last().unwrap();
    assert_eq!(end["stop_reason"], "reset_required");
    assert_eq!(end["reset_reason"], "conversation_reset_required");
    assert!(end["cursor"].is_null());
    server.abort();
    host.shutdown().await?;
    Ok(())
}

/// A reset stream is not a completed observation: the CLI keeps the end
/// receipt as the diagnosis and must not report success through its exit code.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tail_follow_reset_required_exits_non_zero_after_the_end_receipt() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    let client = LocalClient::remote(host.config().as_ref().clone(), base.clone(), "test-token")?;
    let snapshot: Value = client
        .get_json("/agents/default/conversation?limit=20")
        .await?;
    let cursor = snapshot["snapshot_cursor"]
        .as_str()
        .expect("snapshot cursor")
        .to_owned();
    append_progress(&host, "round-two", "new progress")?;
    append_progress(&host, "round-three", "more progress")?;
    let head = host
        .runtime_db()
        .audit_events()
        .max_event_seq(Some("default"))?;
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO audit_event_retention_watermarks (scope_key, oldest_retained_seq)
             VALUES ('agent:default', ?1)",
            [i64::try_from(head)?],
        )?;
        Ok(())
    })?;

    let home = tempfile::tempdir()?;
    // The CLI reaches the server over HTTP. The unix-socket stream transport
    // cannot yet surface a non-2xx stream response: it would report the reset
    // as an open timeout instead of the end receipt.
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HOLON_HOME", home.path())
        .env(
            "HOLON_SOCKET_PATH",
            home.path().join("run").join("missing.sock"),
        )
        .env("HOLON_HTTP_ADDR", base.trim_start_matches("http://"))
        .env("HOLON_CONTROL_TOKEN", "test-token")
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .kill_on_drop(true)
        .args([
            "--json", "tail", "--agent", "default", "--follow", "--cursor", &cursor,
        ]);
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .expect("tail --follow should end after its end receipt")?;
    server.abort();
    host.shutdown().await?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let diagnostics = format!("stdout:\n{stdout}\nstderr:\n{stderr}");
    let stream = records(output.stdout.as_slice());
    let Some(end) = stream.last() else {
        panic!("tail should end with a receipt\n{diagnostics}");
    };
    assert_eq!(end["type"], "end", "{diagnostics}");
    assert_eq!(end["stop_reason"], "reset_required", "{diagnostics}");
    assert_eq!(
        end["reset_reason"], "conversation_reset_required",
        "{diagnostics}"
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a reset stream is not a completed observation\n{diagnostics}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_turn_resume_exposes_a_bounded_window_not_a_false_gap() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    for index in 0..101 {
        append_progress(
            &host,
            &format!("old-{index}"),
            &format!("old progress {index}"),
        )?;
    }
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "test-token")?;
    let snapshot: Value = client
        .get_json("/agents/default/conversation?limit=20")
        .await?;
    append_progress(&host, "late", "latest progress")?;
    let mut follow = options();
    follow.follow = true;
    follow.cursor = Some(snapshot["snapshot_cursor"].as_str().unwrap().into());
    follow.max_events = 200;
    follow.max_bytes = 131072;
    follow.timeout_ms = 1000;
    let mut output = Vec::new();
    observe(&client, "default", &follow, &mut output).await?;
    let lines = records(&output);
    assert!(lines.iter().any(|line| line["text"] == "latest progress"));
    let end = lines.last().unwrap();
    assert_eq!(end["stop_reason"], "timeout");
    assert_eq!(end["resume_coverage_unknown"], true);
    assert_eq!(end["snapshot_truncated"], true);
    assert!(end["reset_reason"].is_null());
    follow.max_events = 1;
    output.clear();
    observe(&client, "default", &follow, &mut output).await?;
    let lines = records(&output);
    let end = lines.last().unwrap();
    assert_eq!(end["stop_reason"], "budget");
    assert_eq!(end["record_count"], 0);
    assert_eq!(end["cursor"], snapshot["snapshot_cursor"]);
    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_canonical_activity_reports_coverage_and_does_not_advance_follow() -> Result<()> {
    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "test-token")?;
    let snapshot: Value = client
        .get_json("/agents/default/conversation?limit=20")
        .await?;
    append_progress(&host, "missing", "will be retained as a missing source")?;
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "DELETE FROM transcript_entries WHERE evidence_id = 'missing'",
            [],
        )?;
        Ok(())
    })?;
    let mut output = Vec::new();
    observe(&client, "default", &options(), &mut output).await?;
    let lines = records(&output);
    let end = lines.last().unwrap();
    assert_eq!(end["snapshot_truncated"], true);
    assert_eq!(end["activity_coverage"]["reason"], "retention_gap");
    let mut follow = options();
    follow.follow = true;
    follow.cursor = Some(snapshot["snapshot_cursor"].as_str().unwrap().into());
    output.clear();
    observe(&client, "default", &follow, &mut output).await?;
    let lines = records(&output);
    let end = lines.last().unwrap();
    assert_eq!(end["stop_reason"], "reset_required");
    assert_eq!(end["reset_reason"], "activity_coverage_unavailable");
    assert_eq!(end["snapshot_truncated"], true);
    assert_eq!(end["cursor"], snapshot["snapshot_cursor"]);
    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follow_accumulates_truncation_after_an_untruncated_bootstrap() -> Result<()> {
    use std::{
        io,
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::io::AsyncWrite;

    struct AppendAfterBootstrap<'a> {
        host: &'a holon::host::RuntimeHost,
        output: Vec<u8>,
        appended: bool,
    }

    impl AsyncWrite for AppendAfterBootstrap<'_> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            data: &[u8],
        ) -> Poll<io::Result<usize>> {
            let marker = b"canonical brief body";
            if !self.appended && data.windows(marker.len()).any(|part| part == marker) {
                self.appended = true;
                // Bootstrap has observed the old head. Append before stream
                // attachment so hydration is truncated but still overlaps it.
                for index in 0..60 {
                    if let Err(error) = append_progress(
                        self.host,
                        &format!("late-{index}"),
                        &format!("late progress {index}"),
                    ) {
                        return Poll::Ready(Err(io::Error::other(error.to_string())));
                    }
                }
            }
            self.output.extend_from_slice(data);
            Poll::Ready(Ok(data.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    let _guard = REAL_SERVER.lock().await;
    let (host, base, server) = support::spawn_server().await?;
    seed(&host)?;
    for index in 0..50 {
        append_progress(
            &host,
            &format!("old-{index}"),
            &format!("old progress {index}"),
        )?;
    }
    let client = LocalClient::remote(host.config().as_ref().clone(), base, "test-token")?;
    let mut follow = options();
    follow.follow = true;
    follow.max_events = 200;
    follow.max_bytes = 262144;
    let mut output = AppendAfterBootstrap {
        host: &host,
        output: Vec::new(),
        appended: false,
    };
    observe(&client, "default", &follow, &mut output).await?;
    let lines = records(&output.output);
    assert!(lines.iter().any(|line| line["text"] == "late progress 59"));
    let end = lines.last().unwrap();
    assert_eq!(end["stop_reason"], "timeout");
    assert_eq!(end["snapshot_truncated"], true);
    assert_eq!(end["resume_coverage_unknown"], false);
    assert!(end["reset_reason"].is_null());
    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_for_final_brief_updates_tail_runtime_status_last_brief_at_across_reopen() -> Result<()>
{
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    struct PriorThenWaitForFinalProvider {
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl holon::provider::AgentProvider for PriorThenWaitForFinalProvider {
        async fn complete_turn(
            &self,
            _request: holon::provider::ProviderTurnRequest,
        ) -> Result<holon::provider::ProviderTurnResponse> {
            let round = self.calls.fetch_add(1, Ordering::SeqCst);
            let blocks = match round {
                0 => vec![holon::provider::ModelBlock::Text {
                    text: "Prior round brief.".into(),
                }],
                1 => vec![holon::provider::ModelBlock::ToolUse {
                    id: "tail-wait-final".into(),
                    name: "WaitFor".into(),
                    input: json!({
                        "wake": "external",
                        "resource": "github:holon-run/holon#3860-tail",
                        "reason": "wait after delivering final brief",
                        "delivery": "final",
                    }),
                    kind: holon::provider::ModelToolCallKind::Function,
                    provider_data: None,
                }],
                2 => vec![holon::provider::ModelBlock::Text {
                    text: "Final wait brief for tail observation.".into(),
                }],
                _ => panic!("unexpected provider round {round}"),
            };
            Ok(holon::provider::ProviderTurnResponse {
                normalized_token_usage: None,
                blocks,
                stop_reason: None,
                input_tokens: 10,
                output_tokens: 10,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            })
        }
    }

    let _guard = REAL_SERVER.lock().await;
    let test_config = support::TestConfigBuilder::new().build();
    let config = test_config.config().clone();
    let provider = Arc::new(PriorThenWaitForFinalProvider {
        calls: AtomicUsize::new(0),
    });
    let (host, base, server) =
        support::spawn_server_with_config_and_provider(config.clone(), provider).await?;
    let runtime = host.default_runtime().await?;

    let operator_prompt = |text: &str| {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("control".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        )
        .with_admission(
            holon::types::MessageDeliverySurface::HttpControlPrompt,
            holon::types::AdmissionContext::ControlAuthenticated,
        )
    };

    let first_msg = runtime
        .enqueue(operator_prompt("deliver initial brief"))
        .await?;
    support::wait_until(|| {
        Ok(runtime
            .storage()
            .read_recent_turns(10)?
            .iter()
            .any(|turn| turn.input_message_ids.contains(&first_msg.id) && turn.terminal.is_some()))
    })
    .await?;
    let prior_brief = runtime
        .storage()
        .read_recent_briefs(10)?
        .into_iter()
        .find(|brief| brief.text == "Prior round brief.")
        .expect("prior round brief should be committed");

    let wait_msg = runtime
        .enqueue(operator_prompt("deliver final wait brief"))
        .await?;
    support::wait_until(|| {
        Ok(runtime
            .storage()
            .read_recent_turns(10)?
            .iter()
            .any(|turn| turn.input_message_ids.contains(&wait_msg.id) && turn.terminal.is_some()))
    })
    .await?;
    let wait_brief = runtime
        .storage()
        .read_recent_briefs(10)?
        .into_iter()
        .find(|brief| brief.text == "Final wait brief for tail observation.")
        .expect("WaitFor(final) brief should be committed");
    assert!(wait_brief.created_at > prior_brief.created_at);

    let client = LocalClient::remote(host.config().as_ref().clone(), base.clone(), "test-token")?;
    let mut output = Vec::new();
    let original_compact = observe_when_observer_ready(
        &client,
        &options(),
        &mut output,
        OBSERVER_READ_RETRY,
        "original-host",
    )
    .await?;
    assert_eq!(
        serde_json::to_value(original_compact.agent.last_brief_at)?,
        json!(wait_brief.created_at),
        "original host compact read should carry the committed brief timestamp"
    );

    let lines = records(&output);
    assert!(lines
        .iter()
        .any(|line| line["text"] == "Final wait brief for tail observation."));
    let end = lines.last().unwrap();
    assert_eq!(
        end["runtime_status"]["last_brief_at"],
        json!(wait_brief.created_at)
    );

    server.abort();
    host.shutdown().await?;

    // Reopen storage on a fresh RuntimeHost + HTTP server without reinitializing
    // the workspace repository, and verify tail still emits the exact WaitFor(final)
    // brief timestamp.
    let reopened_host = holon::host::RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(holon::provider::StubProvider::new("unused")),
    )?;
    let reopened_router =
        holon::http::router(holon::http::AppState::for_tcp(reopened_host.clone()));
    let listener = tokio::net::TcpListener::bind(&config.http_addr).await?;
    let reopened_addr = listener.local_addr()?;
    let reopened_base = format!("http://127.0.0.1:{}", reopened_addr.port());
    let reopened_server = tokio::spawn(async move {
        axum::serve(listener, reopened_router).await?;
        Ok::<(), anyhow::Error>(())
    });
    let reopened_client = LocalClient::remote(
        reopened_host.config().as_ref().clone(),
        reopened_base.clone(),
        "test-token",
    )?;
    let reopened_compact = observe_when_observer_ready(
        &reopened_client,
        &options(),
        &mut output,
        OBSERVER_READ_RETRY,
        "reopened-host",
    )
    .await?;
    assert_eq!(
        serde_json::to_value(reopened_compact.agent.last_brief_at)?,
        json!(wait_brief.created_at),
        "reopened host compact read should carry the committed brief timestamp"
    );
    let reopened_lines = records(&output);
    assert!(reopened_lines
        .iter()
        .any(|line| line["text"] == "Final wait brief for tail observation."));
    let reopened_end = reopened_lines.last().unwrap();
    assert_eq!(
        reopened_end["runtime_status"]["last_brief_at"],
        json!(wait_brief.created_at)
    );

    reopened_server.abort();
    reopened_host.shutdown().await?;
    Ok(())
}

fn handshake_ok_body() -> Value {
    json!({
        "ok": true,
        "capabilities": ["agents.conversation-read.v1"],
    })
}

fn compact_ok_body(last_brief_at: &str) -> Value {
    json!({
        "identity": {
            "agent_id": "default",
            "status": "active",
            "is_default_agent": true,
        },
        "agent": {
            "id": "default",
            "status": "awake_idle",
            "sleeping_until": null,
            "current_run_id": null,
            "pending": 0,
            "last_wake_reason": null,
            "last_brief_at": last_brief_at,
        },
        "model": {
            "source": "runtime_default",
            "runtime_default_model": "example-provider@default/example-model",
            "effective_model": "example-provider@default/example-model",
        },
        "closure": {
            "outcome": "completed",
            "runtime_posture": "awake",
        },
    })
}

fn observer_client(observer: &scripted_observer::ScriptedObserver) -> Result<LocalClient> {
    let config = support::TestConfigBuilder::new().build();
    LocalClient::remote(config.config().clone(), observer.base.clone(), "test-token")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_observer_readiness_retries_late_transient_busy_within_budget() -> Result<()> {
    let observer = scripted_observer::spawn(
        vec![
            scripted_observer::ScriptedReply::busy(),
            scripted_observer::ScriptedReply::busy_with(Duration::from_millis(2100)),
        ],
        scripted_observer::ScriptedReply::ok(compact_ok_body("2026-12-15T20:00:00Z")),
    )
    .await?;
    let client = observer_client(&observer)?;
    let started = Instant::now();
    let compact = get_observer_read_ready(&client, OBSERVER_READ_RETRY, "late-recovery").await?;
    let elapsed = started.elapsed();
    assert_eq!(
        serde_json::to_value(compact.agent.last_brief_at)?,
        json!("2026-12-15T20:00:00Z")
    );
    assert_eq!(observer.request_count(COMPACT_OBSERVER_PATH), 3);
    assert!(
        elapsed >= Duration::from_millis(1900),
        "late recovery must succeed past the 1990ms observe read deadline: {elapsed:?}"
    );
    assert!(
        elapsed < OBSERVER_READ_RETRY.budget,
        "late recovery must stay within the 3s budget: {elapsed:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_observer_readiness_exhaustion_preserves_runtime_db_busy() -> Result<()> {
    let observer =
        scripted_observer::spawn(Vec::new(), scripted_observer::ScriptedReply::busy()).await?;
    let client = observer_client(&observer)?;
    let started = Instant::now();
    let error = get_observer_read_ready(&client, OBSERVER_READ_RETRY, "sustained-busy")
        .await
        .expect_err("sustained busy must fail after the bounded budget");
    let http = error
        .downcast_ref::<LocalHttpError>()
        .expect("exhaustion must preserve the typed busy error");
    assert_eq!(http.path, COMPACT_OBSERVER_PATH);
    assert_eq!(http.status_code, 503);
    assert_eq!(http.code.as_deref(), Some("runtime_db_busy"));
    assert_eq!(http.retryable, Some(true));
    assert!(observer.request_count(COMPACT_OBSERVER_PATH) > 1);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= OBSERVER_READ_RETRY.budget - Duration::from_millis(200),
        "retry must consume the bounded budget: {elapsed:?}"
    );
    assert!(
        elapsed <= OBSERVER_READ_RETRY.budget + Duration::from_secs(1),
        "retry must stay within the 3s budget: {elapsed:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_observer_readiness_rejects_non_retryable_and_non_target_gets() -> Result<()> {
    let cases = [
        (
            "503 retryable=false runtime_db_busy",
            scripted_observer::ScriptedReply::error(503, "runtime_db_busy", false),
            503u16,
            "runtime_db_busy",
        ),
        (
            "503 retryable=true other error code",
            scripted_observer::ScriptedReply::error(503, "projection_stale_unhandled", true),
            503u16,
            "projection_stale_unhandled",
        ),
        (
            "non-503 runtime_db_busy",
            scripted_observer::ScriptedReply::error(500, "runtime_db_busy", true),
            500u16,
            "runtime_db_busy",
        ),
    ];
    for (label, reply, expected_status, expected_code) in cases {
        let observer =
            scripted_observer::spawn(vec![reply], scripted_observer::ScriptedReply::busy()).await?;
        let client = observer_client(&observer)?;
        let error = get_observer_read_ready(&client, OBSERVER_READ_RETRY, label)
            .await
            .expect_err(label);
        let http = error
            .downcast_ref::<LocalHttpError>()
            .unwrap_or_else(|| panic!("{label}: expected typed LocalHttpError"));
        assert_eq!(http.path, COMPACT_OBSERVER_PATH, "{label}");
        assert_eq!(http.status_code, expected_status, "{label}");
        assert_eq!(http.code.as_deref(), Some(expected_code), "{label}");
        assert_eq!(
            observer.request_count(COMPACT_OBSERVER_PATH),
            1,
            "{label}: non-retryable read must fail without retry"
        );
    }

    // A non-target GET on the real observation path receives the same
    // retryable busy response and must fail without retry.
    let observer = scripted_observer::spawn(
        vec![
            scripted_observer::ScriptedReply::ok(compact_ok_body("2026-12-15T20:00:00Z")),
            scripted_observer::ScriptedReply::busy(),
        ],
        scripted_observer::ScriptedReply::busy(),
    )
    .await?;
    let client = observer_client(&observer)?;
    let mut output = Vec::new();
    let error = observe_when_observer_ready(
        &client,
        &options(),
        &mut output,
        OBSERVER_READ_RETRY,
        "non-target",
    )
    .await
    .expect_err("non-target GET must not retry retryable busy responses");
    let http = error
        .downcast_ref::<LocalHttpError>()
        .expect("non-target failure must preserve the typed error");
    assert_eq!(http.path, "/api/handshake");
    assert_eq!(http.status_code, 503);
    assert_eq!(http.code.as_deref(), Some("runtime_db_busy"));
    assert_eq!(
        observer.request_count(COMPACT_OBSERVER_PATH),
        1,
        "only the pre-read compact GET is requested"
    );
    assert_eq!(
        observer.request_count("/api/handshake"),
        1,
        "non-target GET must be requested only once"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observe_when_observer_ready_returns_busy_without_retrying_past_deadline() -> Result<()> {
    let retry = ObserverReadRetry {
        budget: Duration::from_millis(1000),
        backoff: Duration::from_millis(800),
    };
    let observer = scripted_observer::spawn(
        vec![
            scripted_observer::ScriptedReply::ok(compact_ok_body("2026-12-15T20:00:00Z")),
            scripted_observer::ScriptedReply::ok(handshake_ok_body()),
            scripted_observer::ScriptedReply::busy_with(Duration::from_millis(300)),
        ],
        scripted_observer::ScriptedReply::busy(),
    )
    .await?;
    let client = observer_client(&observer)?;
    let mut output = Vec::new();
    let error =
        observe_when_observer_ready(&client, &options(), &mut output, retry, "cross-deadline")
            .await
            .expect_err("a busy observation whose backoff crosses the deadline must fail");
    let http = error
        .downcast_ref::<LocalHttpError>()
        .expect("deadline expiry must preserve the last typed busy error");
    assert_eq!(http.path, COMPACT_OBSERVER_PATH);
    assert_eq!(http.status_code, 503);
    assert_eq!(http.code.as_deref(), Some("runtime_db_busy"));
    assert_eq!(http.retryable, Some(true));
    assert_eq!(
        observer.request_count(COMPACT_OBSERVER_PATH),
        2,
        "no observation retry may start after the backoff crosses the shared deadline"
    );
    assert_eq!(observer.request_count("/api/handshake"), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_observer_readiness_preserves_observed_timestamp() -> Result<()> {
    let wrong_timestamp = "2000-01-01T00:00:00Z";
    let observer = scripted_observer::spawn(
        vec![scripted_observer::ScriptedReply::busy()],
        scripted_observer::ScriptedReply::ok(compact_ok_body(wrong_timestamp)),
    )
    .await?;
    let client = observer_client(&observer)?;
    let compact = get_observer_read_ready(&client, OBSERVER_READ_RETRY, "wrong-timestamp").await?;
    assert_eq!(observer.request_count(COMPACT_OBSERVER_PATH), 2);
    assert_eq!(
        serde_json::to_value(compact.agent.last_brief_at)?,
        json!(wrong_timestamp)
    );
    Ok(())
}

mod scripted_observer {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    use axum::{
        extract::State,
        http::{StatusCode, Uri},
        response::{IntoResponse, Response},
        Json, Router,
    };
    use serde_json::{json, Value};
    use tokio::{
        net::TcpListener,
        task::JoinHandle,
        time::{sleep, Duration},
    };

    #[derive(Clone)]
    pub struct ScriptedReply {
        status: StatusCode,
        body: Value,
        delay: Duration,
    }

    impl ScriptedReply {
        pub fn busy() -> Self {
            Self::busy_with(Duration::ZERO)
        }

        pub fn busy_with(delay: Duration) -> Self {
            Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                body: json!({
                    "ok": false,
                    "error": "observer publication is temporarily unavailable",
                    "code": "runtime_db_busy",
                    "retryable": true,
                }),
                delay,
            }
        }

        pub fn error(status: u16, code: &str, retryable: bool) -> Self {
            Self {
                status: StatusCode::from_u16(status).expect("valid scripted status"),
                body: json!({
                    "ok": false,
                    "error": "scripted observer error",
                    "code": code,
                    "retryable": retryable,
                }),
                delay: Duration::ZERO,
            }
        }

        pub fn ok(body: Value) -> Self {
            Self {
                status: StatusCode::OK,
                body,
                delay: Duration::ZERO,
            }
        }
    }

    struct ScriptedObserverState {
        queued: Mutex<VecDeque<ScriptedReply>>,
        fallback: ScriptedReply,
        requests: Arc<Mutex<Vec<String>>>,
    }

    pub struct ScriptedObserver {
        pub base: String,
        requests: Arc<Mutex<Vec<String>>>,
        server: JoinHandle<()>,
    }

    impl Drop for ScriptedObserver {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    impl ScriptedObserver {
        pub fn request_count(&self, path_and_query: &str) -> usize {
            self.requests
                .lock()
                .expect("scripted observer requests")
                .iter()
                .filter(|request| request.as_str() == path_and_query)
                .count()
        }
    }

    pub async fn spawn(
        queued: Vec<ScriptedReply>,
        fallback: ScriptedReply,
    ) -> anyhow::Result<ScriptedObserver> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(ScriptedObserverState {
            queued: Mutex::new(queued.into()),
            fallback,
            requests: Arc::clone(&requests),
        });
        let router = Router::new().fallback(reply).with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(ScriptedObserver {
            base: format!("http://{addr}"),
            requests,
            server,
        })
    }

    async fn reply(State(state): State<Arc<ScriptedObserverState>>, uri: Uri) -> Response {
        let path_and_query = uri
            .path_and_query()
            .map(|value| value.as_str().to_string())
            .unwrap_or_else(|| uri.path().to_string());
        state
            .requests
            .lock()
            .expect("scripted observer requests")
            .push(path_and_query);
        let reply = {
            let mut queued = state.queued.lock().expect("scripted observer queue");
            queued.pop_front().unwrap_or_else(|| state.fallback.clone())
        };
        if !reply.delay.is_zero() {
            sleep(reply.delay).await;
        }
        (reply.status, Json(reply.body)).into_response()
    }
}
