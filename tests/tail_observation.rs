mod support;

use observer_proxy::{CompactFault, InjectedObserverError};

use anyhow::Result;
use holon::{
    client::LocalClient,
    config::ControlAuthMode,
    tail::{observe, TailOptions},
    types::{
        brief_created_event_for, AuditEvent, AuthorityClass, BriefKind, BriefRecord,
        ContinuationTriggerKind, MessageBody, MessageEnvelope, MessageKind, MessageOrigin,
        Priority, TranscriptEntry, TranscriptEntryKind, TurnRecord, TurnTriggerSummary,
    },
};
use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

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

    // Observe through a retrying read proxy so transient observer publication
    // busy responses on the first read are retried within the bounded budget
    // without rerunning the whole observation. The phase labels distinguish
    // the original host read from the reopened host read.
    let original_proxy =
        observer_proxy::spawn_observer_read_proxy(&base, "original-host", CompactFault::None, None)
            .await?;
    let client = LocalClient::remote(
        host.config().as_ref().clone(),
        original_proxy.base(),
        "test-token",
    )?;
    let mut output = Vec::new();
    observe(&client, "default", &options(), &mut output).await?;
    let lines = records(&output);
    assert!(lines
        .iter()
        .any(|line| line["text"] == "Final wait brief for tail observation."));
    let end = lines.last().unwrap();
    assert_eq!(
        end["runtime_status"]["last_brief_at"],
        json!(wait_brief.created_at)
    );
    let original_compact = original_proxy
        .records()
        .into_iter()
        .find(|record| record.phase == "original-host" && record.path.contains("detail=compact"))
        .expect("original host observer read must be recorded");
    // The original host can itself hit a transient busy read; the proxy must
    // absorb it within budget rather than the assertion assuming no retry.
    assert!(
        original_compact.attempts >= 1,
        "original host observer read must be observed"
    );
    eprintln!(
        "original host observer read elapsed: {:?}",
        original_compact.elapsed
    );
    drop(original_proxy);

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
    let reopened_proxy = observer_proxy::spawn_observer_read_proxy(
        &reopened_base,
        "reopened-host",
        CompactFault::Remaining {
            left: 2,
            response: InjectedObserverError::new(503, "runtime_db_busy", true),
        },
        None,
    )
    .await?;
    let reopened_client = LocalClient::remote(
        reopened_host.config().as_ref().clone(),
        reopened_proxy.base(),
        "test-token",
    )?;
    output.clear();
    observe(&reopened_client, "default", &options(), &mut output).await?;
    let reopened_lines = records(&output);
    assert!(reopened_lines
        .iter()
        .any(|line| line["text"] == "Final wait brief for tail observation."));
    let reopened_end = reopened_lines.last().unwrap();
    assert_eq!(
        reopened_end["runtime_status"]["last_brief_at"],
        json!(wait_brief.created_at)
    );
    let reopened_compact = reopened_proxy
        .records()
        .into_iter()
        .find(|record| record.phase == "reopened-host" && record.path.contains("detail=compact"))
        .expect("reopened host observer read must be recorded");
    assert!(
        reopened_compact.attempts >= 3,
        "reopened host first read must retry both transient busy responses"
    );
    assert_eq!(reopened_compact.status, 200);
    assert!(reopened_compact.elapsed < observer_proxy::OBSERVER_READ_TIMEOUT);
    eprintln!(
        "reopened host observer read elapsed: {:?}",
        reopened_compact.elapsed
    );

    // Retrying transient busy must not mask a divergent timestamp: the same
    // equality assertion still fails when last_brief_at does not match.
    let wrong_timestamp = "2000-01-01T00:00:00Z";
    let wrong_proxy = observer_proxy::spawn_observer_read_proxy(
        &reopened_base,
        "reopened-host-wrong-timestamp",
        CompactFault::Remaining {
            left: 1,
            response: InjectedObserverError::new(503, "runtime_db_busy", true),
        },
        Some(wrong_timestamp),
    )
    .await?;
    let wrong_client = LocalClient::remote(
        reopened_host.config().as_ref().clone(),
        wrong_proxy.base(),
        "test-token",
    )?;
    output.clear();
    observe(&wrong_client, "default", &options(), &mut output).await?;
    let wrong_lines = records(&output);
    assert!(wrong_lines
        .iter()
        .any(|line| line["text"] == "Final wait brief for tail observation."));
    let wrong_end = wrong_lines.last().unwrap();
    assert_eq!(
        wrong_end["runtime_status"]["last_brief_at"],
        json!(wrong_timestamp)
    );
    let timestamp_assertion = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_eq!(
            wrong_end["runtime_status"]["last_brief_at"],
            json!(wait_brief.created_at)
        );
    }));
    assert!(
        timestamp_assertion.is_err(),
        "a divergent last_brief_at must still fail the timestamp assertion"
    );
    let wrong_compact = wrong_proxy
        .records()
        .into_iter()
        .find(|record| {
            record.phase == "reopened-host-wrong-timestamp"
                && record.path.contains("detail=compact")
        })
        .expect("wrong-timestamp observer read must be recorded");
    assert!(
        wrong_compact.attempts >= 2,
        "wrong-timestamp observer read must retry its injected busy response"
    );
    drop(wrong_proxy);
    drop(reopened_proxy);

    reopened_server.abort();
    reopened_host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_read_retry_keeps_non_retryable_and_other_errors() -> Result<()> {
    let test_config = support::TestConfigBuilder::new().build();
    let config = test_config.config().clone();
    let (upstream_base, upstream) = observer_proxy::spawn_handshake_upstream().await?;
    let cases = [
        (
            "503 retryable=false runtime_db_busy",
            InjectedObserverError::new(503, "runtime_db_busy", false),
            503u16,
            "runtime_db_busy",
        ),
        (
            "503 retryable=true other error code",
            InjectedObserverError::new(503, "projection_stale_unhandled", true),
            503u16,
            "projection_stale_unhandled",
        ),
        (
            "non-503 runtime_db_busy",
            InjectedObserverError::new(500, "runtime_db_busy", true),
            500u16,
            "runtime_db_busy",
        ),
    ];
    for (label, fault, expected_status, expected_code) in cases {
        let proxy = observer_proxy::spawn_observer_read_proxy(
            &upstream_base,
            "negative-host",
            CompactFault::Always(fault),
            None,
        )
        .await?;
        let client = LocalClient::remote(config.clone(), proxy.base(), "test-token")?;
        let mut output = Vec::new();
        let mut tail_options = options();
        tail_options.timeout_ms = 5000;
        let error = observe(&client, "default", &tail_options, &mut output)
            .await
            .expect_err(label);
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!("HTTP {expected_status}")),
            "{label}: {message}"
        );
        assert!(message.contains(expected_code), "{label}: {message}");
        let compact = proxy
            .records()
            .into_iter()
            .find(|record| record.path.contains("detail=compact"))
            .expect("compact observer read must be recorded");
        assert_eq!(
            compact.attempts, 1,
            "{label}: non-retryable read must fail immediately without retry"
        );
        assert_eq!(compact.status, expected_status);
        assert_eq!(compact.final_code.as_deref(), Some(expected_code));
        assert!(compact.elapsed < tokio::time::Duration::from_secs(1));
    }
    upstream.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_read_retry_exhaustion_preserves_runtime_db_busy() -> Result<()> {
    let test_config = support::TestConfigBuilder::new().build();
    let config = test_config.config().clone();
    let (upstream_base, upstream) = observer_proxy::spawn_handshake_upstream().await?;
    let proxy = observer_proxy::spawn_observer_read_proxy(
        &upstream_base,
        "reopened-host-sustained-busy",
        CompactFault::Always(InjectedObserverError::new(503, "runtime_db_busy", true)),
        None,
    )
    .await?;
    let client = LocalClient::remote(config.clone(), proxy.base(), "test-token")?;
    let mut output = Vec::new();
    let mut tail_options = options();
    tail_options.timeout_ms = 5000;
    let error = observe(&client, "default", &tail_options, &mut output)
        .await
        .expect_err("sustained busy must fail after the bounded budget");
    let message = format!("{error:#}");
    assert!(message.contains("HTTP 503"), "{message}");
    assert!(message.contains("runtime_db_busy"), "{message}");
    let compact = proxy
        .records()
        .into_iter()
        .find(|record| record.path.contains("detail=compact"))
        .expect("compact observer read must be recorded");
    assert!(compact.attempts > 1, "busy read must keep retrying");
    assert_eq!(compact.status, 503);
    assert_eq!(compact.final_code.as_deref(), Some("runtime_db_busy"));
    assert!(
        compact.elapsed >= tokio::time::Duration::from_millis(2800),
        "retry must consume the bounded budget: {:?}",
        compact.elapsed
    );
    assert!(
        compact.elapsed <= tokio::time::Duration::from_secs(4),
        "retry must stay within the 3s wall clock budget: {:?}",
        compact.elapsed
    );
    upstream.abort();
    Ok(())
}

mod observer_proxy {
    use std::sync::{Arc, Mutex};

    use anyhow::{Context, Result};
    use axum::{
        body::{to_bytes, Body},
        extract::{Request, State},
        http::{header::CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
        response::{IntoResponse, Response},
        routing::get,
        Json, Router,
    };
    use serde_json::{json, Value};
    use tokio::{
        net::TcpListener,
        task::JoinHandle,
        time::{sleep, timeout_at, Duration, Instant},
    };

    pub const OBSERVER_READ_TIMEOUT: Duration = Duration::from_secs(3);
    const COMPACT_PATH: &str = "/api/agents/default";
    const COMPACT_QUERY: &str = "detail=compact";

    #[derive(Clone, Debug)]
    pub struct InjectedObserverError {
        status: StatusCode,
        body: Value,
    }

    impl InjectedObserverError {
        pub fn new(status: u16, code: &str, retryable: bool) -> Self {
            Self {
                status: StatusCode::from_u16(status).expect("valid injected status"),
                body: json!({
                    "ok": false,
                    "error": "observer publication is temporarily unavailable",
                    "code": code,
                    "retryable": retryable,
                }),
            }
        }
    }

    #[derive(Clone)]
    pub enum CompactFault {
        None,
        Remaining {
            left: usize,
            response: InjectedObserverError,
        },
        Always(InjectedObserverError),
    }

    #[derive(Clone, Debug)]
    pub struct ObserverReadRecord {
        pub phase: &'static str,
        pub path: String,
        pub attempts: usize,
        pub elapsed: Duration,
        pub status: u16,
        pub final_code: Option<String>,
    }

    struct ObserverProxyState {
        upstream: String,
        phase: &'static str,
        http: reqwest::Client,
        faults: Mutex<CompactFault>,
        rewrite_last_brief_at: Option<String>,
        records: Arc<Mutex<Vec<ObserverReadRecord>>>,
    }

    pub struct ObserverProxy {
        base: String,
        server: JoinHandle<Result<()>>,
        records: Arc<Mutex<Vec<ObserverReadRecord>>>,
    }

    impl ObserverProxy {
        pub fn base(&self) -> &str {
            &self.base
        }

        pub fn records(&self) -> Vec<ObserverReadRecord> {
            self.records.lock().expect("observer proxy records").clone()
        }
    }

    impl Drop for ObserverProxy {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    struct ProxyResponse {
        status: StatusCode,
        headers: HeaderMap,
        body: Vec<u8>,
    }

    impl ProxyResponse {
        fn json(status: StatusCode, body: Value) -> Self {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            Self {
                status,
                headers,
                body: serde_json::to_vec(&body).expect("serialize injected proxy response"),
            }
        }

        fn is_retryable_runtime_db_busy_503(&self) -> bool {
            self.status == StatusCode::SERVICE_UNAVAILABLE
                && serde_json::from_slice::<Value>(&self.body)
                    .ok()
                    .is_some_and(|error| {
                        error.get("code").and_then(Value::as_str) == Some("runtime_db_busy")
                            && error.get("retryable").and_then(Value::as_bool) == Some(true)
                    })
        }

        fn error_code(&self) -> Option<String> {
            serde_json::from_slice::<Value>(&self.body)
                .ok()
                .and_then(|value| {
                    value
                        .get("code")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
        }

        fn rewrite_compact_last_brief_at(&mut self, timestamp: &str) {
            let Ok(mut payload) = serde_json::from_slice::<Value>(&self.body) else {
                return;
            };
            let Some(slot) = payload.pointer_mut("/agent/last_brief_at") else {
                return;
            };
            *slot = json!(timestamp);
            if let Ok(body) = serde_json::to_vec(&payload) {
                self.body = body;
            }
        }

        fn into_axum_response(self) -> Response {
            let mut response = Response::new(Body::from(self.body));
            *response.status_mut() = self.status;
            for (name, value) in self.headers.iter() {
                response.headers_mut().append(name.clone(), value.clone());
            }
            response
        }
    }

    pub async fn spawn_observer_read_proxy(
        upstream: &str,
        phase: &'static str,
        faults: CompactFault,
        rewrite_last_brief_at: Option<&str>,
    ) -> Result<ObserverProxy> {
        let records = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(ObserverProxyState {
            upstream: upstream.to_string(),
            phase,
            http: reqwest::Client::builder()
                .no_proxy()
                .build()
                .context("build observer read proxy client")?,
            faults: Mutex::new(faults),
            rewrite_last_brief_at: rewrite_last_brief_at.map(str::to_string),
            records: Arc::clone(&records),
        });
        let router = Router::new()
            .fallback(proxy_request)
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await?;
            Ok::<(), anyhow::Error>(())
        });
        Ok(ObserverProxy {
            base: format!("http://{addr}"),
            server,
            records,
        })
    }

    pub async fn spawn_handshake_upstream() -> Result<(String, JoinHandle<Result<()>>)> {
        let router = Router::new()
            .route(
                "/api/handshake",
                get(|| async {
                    Json(json!({
                        "capabilities": ["agents.conversation-read.v1"],
                    }))
                }),
            )
            .fallback(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "ok": false,
                        "error": "unexpected fake upstream request",
                        "code": "not_found",
                        "retryable": false,
                    })),
                )
            });
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await?;
            Ok(())
        });
        Ok((format!("http://{addr}"), server))
    }

    impl ObserverProxyState {
        fn take_fault(&self) -> Option<InjectedObserverError> {
            let mut faults = self.faults.lock().expect("observer proxy faults");
            match &mut *faults {
                CompactFault::None => None,
                CompactFault::Always(response) => Some(response.clone()),
                CompactFault::Remaining { left, response } => {
                    if *left == 0 {
                        None
                    } else {
                        *left -= 1;
                        Some(response.clone())
                    }
                }
            }
        }
    }

    async fn proxy_request(
        State(state): State<Arc<ObserverProxyState>>,
        request: Request,
    ) -> Response {
        let method = request.method().clone();
        let path = request.uri().path().to_string();
        let query = request.uri().query().map(str::to_string);
        let path_and_query = request
            .uri()
            .path_and_query()
            .map(|value| value.as_str().to_string())
            .unwrap_or_else(|| path.clone());
        let headers = request.headers().clone();
        let body = match to_bytes(request.into_body(), 1024 * 1024).await {
            Ok(body) => body,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("observer proxy body read failed: {error}"),
                )
                    .into_response();
            }
        };
        let is_get = method == Method::GET;
        let is_compact_read =
            is_get && path == COMPACT_PATH && query.as_deref() == Some(COMPACT_QUERY);
        let deadline = Instant::now() + OBSERVER_READ_TIMEOUT;
        let started = Instant::now();
        let mut attempts = 0usize;
        let mut last_retryable = None;
        let mut response = loop {
            attempts += 1;
            let attempt = if is_compact_read {
                match state.take_fault() {
                    Some(fault) => Ok(Ok(ProxyResponse::json(fault.status, fault.body))),
                    None => {
                        timeout_at(
                            deadline,
                            forward_request(
                                &state.http,
                                &state.upstream,
                                &method,
                                &path_and_query,
                                &headers,
                                &body,
                            ),
                        )
                        .await
                    }
                }
            } else {
                timeout_at(
                    deadline,
                    forward_request(
                        &state.http,
                        &state.upstream,
                        &method,
                        &path_and_query,
                        &headers,
                        &body,
                    ),
                )
                .await
            };
            let response = match attempt {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        format!("observer proxy upstream request failed: {error:#}"),
                    )
                        .into_response();
                }
                Err(_) => match last_retryable.take() {
                    Some(response) => break response,
                    None => {
                        return (
                            StatusCode::GATEWAY_TIMEOUT,
                            "observer proxy upstream request timed out",
                        )
                            .into_response();
                    }
                },
            };
            if is_get && response.is_retryable_runtime_db_busy_503() {
                if Instant::now() >= deadline {
                    break response;
                }
                last_retryable = Some(response);
                let remaining = deadline.saturating_duration_since(Instant::now());
                sleep(remaining.min(Duration::from_millis(20))).await;
                if Instant::now() >= deadline {
                    break last_retryable
                        .take()
                        .expect("last retryable response must exist");
                }
                continue;
            }
            break response;
        };
        if is_compact_read && response.status == StatusCode::OK {
            if let Some(timestamp) = state.rewrite_last_brief_at.as_deref() {
                response.rewrite_compact_last_brief_at(timestamp);
            }
        }
        let elapsed = started.elapsed();
        let final_code = response.error_code();
        eprintln!(
            "[observer-read:{}] {} {} attempts={} elapsed={:?} status={} code={:?}",
            state.phase,
            method,
            path_and_query,
            attempts,
            elapsed,
            response.status.as_u16(),
            final_code
        );
        state
            .records
            .lock()
            .expect("observer proxy records")
            .push(ObserverReadRecord {
                phase: state.phase,
                path: path_and_query,
                attempts,
                elapsed,
                status: response.status.as_u16(),
                final_code,
            });
        response.into_axum_response()
    }

    async fn forward_request(
        http: &reqwest::Client,
        upstream: &str,
        method: &Method,
        path_and_query: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<ProxyResponse> {
        let url = format!("{upstream}{path_and_query}");
        let method = reqwest::Method::from_bytes(method.as_str().as_bytes())
            .context("observer proxy request method")?;
        let mut builder = http.request(method, url);
        for (name, value) in headers {
            if matches!(
                name.as_str(),
                "host" | "content-length" | "connection" | "transfer-encoding" | "accept-encoding"
            ) {
                continue;
            }
            let header_name = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes())?;
            let header_value = reqwest::header::HeaderValue::from_bytes(value.as_bytes())?;
            builder = builder.header(header_name, header_value);
        }
        if !body.is_empty() {
            builder = builder.body(body.to_vec());
        }
        let response = builder
            .send()
            .await
            .context("observer proxy upstream send")?;
        let status = StatusCode::from_u16(response.status().as_u16())
            .context("observer proxy upstream status")?;
        let mut response_headers = HeaderMap::new();
        for (name, value) in response.headers() {
            if matches!(
                name.as_str(),
                "content-length" | "transfer-encoding" | "connection" | "content-encoding"
            ) {
                continue;
            }
            let header_name = HeaderName::from_bytes(name.as_str().as_bytes())?;
            let header_value = HeaderValue::from_bytes(value.as_bytes())?;
            response_headers.append(header_name, header_value);
        }
        let body = response
            .bytes()
            .await
            .context("observer proxy upstream body")?
            .to_vec();
        Ok(ProxyResponse {
            status,
            headers: response_headers,
            body,
        })
    }
}
