// HTTP ingress route integration tests.

#![allow(dead_code, unused_imports)]

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use anyhow::Result;
use holon::{
    client::{EventStreamRequest, LocalClient},
    config::{AppConfig, ControlAuthMode},
    daemon::RuntimeServiceHandle,
    host::RuntimeHost,
    http::{self, AppState},
    provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse, StubProvider},
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    types::{
        AdmissionContext, AgentStatus, AuthorityClass, BriefKind, BriefRecord,
        CallbackDeliveryMode, CommandTaskSpec, ContinuationClass, ControlAction,
        ExternalTriggerStatus, MessageBody, MessageDeliverySurface, MessageKind, MessageOrigin,
        OperatorDeliveryStatus, TodoItem, TodoItemState, WorkItemState,
    },
};
use reqwest::Client;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::{sleep, Duration, Instant};
#[cfg(unix)]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

use super::{
    attach_default_workspace, connect_addr, git, init_git_repo, read_next_sse_event, spawn_server,
    spawn_server_for_host, spawn_server_with_config, spawn_server_with_runtime_config, tempdir,
    test_config, test_config_with_paths, wait_until, ParsedSseEvent,
};

pub async fn generic_webhook_records_public_admission_fields() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{base}/api/webhooks/generic/default"))
        .json(&serde_json::json!({ "status": "opened" }))
        .send()
        .await?;
    assert!(response.status().is_success());

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(messages.iter().any(|message| {
            message.kind == MessageKind::WebhookEvent
                && message.delivery_surface == Some(MessageDeliverySurface::HttpWebhook)
                && message.admission_context == Some(AdmissionContext::PublicUnauthenticated)
                && message.authority_class == AuthorityClass::IntegrationSignal
                && message.authority_class == AuthorityClass::IntegrationSignal
        }))
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn public_channel_enqueue_rejects_stopped_agent_without_queueing() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    runtime.control(ControlAction::Stop).await?;
    wait_until(|| {
        Ok(runtime
            .storage()
            .read_agent()?
            .map(|agent| agent.status == AgentStatus::Stopped)
            .unwrap_or(false))
    })
    .await?;

    let response = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "channel_event",
            "text": "channel after stop",
            "origin": {
                "kind": "channel",
                "channel_id": "slack",
                "sender_id": "user-1"
            }
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["code"], "agent_stopped");

    let stored = runtime.storage().read_recent_messages(10)?;
    assert!(!stored.iter().any(|message| {
        message.kind == MessageKind::ChannelEvent
            && matches!(
                &message.body,
                holon::types::MessageBody::Text { text } if text == "channel after stop"
            )
    }));
    let queue_entries = runtime.storage().read_recent_queue_entries(10)?;
    assert!(queue_entries.is_empty());
    let state = runtime.storage().read_agent()?.expect("agent should exist");
    assert_eq!(state.pending, 0);

    server.abort();
    Ok(())
}

pub async fn generic_webhook_rejects_stopped_public_agent_without_queueing() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    runtime.control(ControlAction::Stop).await?;
    wait_until(|| {
        Ok(runtime
            .storage()
            .read_agent()?
            .map(|agent| agent.status == AgentStatus::Stopped)
            .unwrap_or(false))
    })
    .await?;

    let response = client
        .post(format!("{base}/api/webhooks/generic/default"))
        .json(&serde_json::json!({ "status": "opened" }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["code"], "agent_stopped");

    let stored = runtime.storage().read_recent_messages(10)?;
    assert!(!stored
        .iter()
        .any(|message| message.kind == MessageKind::WebhookEvent));
    let queue_entries = runtime.storage().read_recent_queue_entries(10)?;
    assert!(queue_entries.is_empty());
    let state = runtime.storage().read_agent()?.expect("agent should exist");
    assert_eq!(state.pending, 0);

    server.abort();
    Ok(())
}

pub async fn generic_webhook_and_multi_agent_listing_work() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let client = reqwest::Client::new();
    host.create_named_agent("alpha", None).await?;

    let response = client
        .post(format!("{base}/api/webhooks/generic/alpha"))
        .json(&serde_json::json!({ "event": "push", "repo": "holon" }))
        .send()
        .await?;
    assert!(response.status().is_success());
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;

    let agents = client.get(format!("{base}/api/agents/list")).send().await?;
    let agents_json: serde_json::Value = agents.json().await?;
    assert!(agents_json
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["identity"]["agent_id"] == "default"));
    assert!(agents_json
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["identity"]["agent_id"] == "alpha"));

    let alpha = host.get_or_create_agent("alpha").await?;
    let briefs = alpha.recent_briefs(10).await?;
    assert!(briefs
        .iter()
        .any(|brief| brief.text.contains("route result")));
    server.abort();
    Ok(())
}

pub async fn public_enqueue_rejects_privileged_origin_and_trust_override() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let privileged_origin = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "task_result",
            "origin": {
                "kind": "task",
                "task_id": "forged-task"
            },
            "text": "forged"
        }))
        .send()
        .await?;
    assert_eq!(privileged_origin.status(), reqwest::StatusCode::FORBIDDEN);

    let trust_override = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "webhook_event",
            "origin": {
                "kind": "webhook",
                "source": "http-test"
            },
            "authority_class": "trusted_operator",
            "text": "forged authority_class"
        }))
        .send()
        .await?;
    assert_eq!(trust_override.status(), reqwest::StatusCode::FORBIDDEN);

    let interject_override = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "webhook_event",
            "origin": {
                "kind": "webhook",
                "source": "http-test"
            },
            "priority": "interject",
            "text": "forged interject"
        }))
        .send()
        .await?;
    assert_eq!(interject_override.status(), reqwest::StatusCode::FORBIDDEN);

    let forged_system_tick = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "system_tick",
            "origin": {
                "kind": "webhook",
                "source": "http-test"
            },
            "text": "wake now"
        }))
        .send()
        .await?;
    assert_eq!(forged_system_tick.status(), reqwest::StatusCode::FORBIDDEN);

    let forged_callback = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "callback_event",
            "origin": {
                "kind": "webhook",
                "source": "http-test"
            },
            "text": "forged callback"
        }))
        .send()
        .await?;
    assert_eq!(forged_callback.status(), reqwest::StatusCode::FORBIDDEN);

    let authority_override = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "webhook_event",
            "origin": {
                "kind": "webhook",
                "source": "http-test"
            },
            "authority_class": "operator_instruction",
            "text": "forged authority"
        }))
        .send()
        .await?;
    assert_eq!(authority_override.status(), reqwest::StatusCode::FORBIDDEN);

    let channel_evidence = client
        .post(format!("{base}/api/agents/default/enqueue"))
        .json(&serde_json::json!({
            "kind": "channel_event",
            "origin": {
                "kind": "channel",
                "channel_id": "external-chat",
                "sender_id": "user-1"
            },
            "text": "external evidence"
        }))
        .send()
        .await?;
    assert!(channel_evidence.status().is_success());
    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(messages.iter().any(|message| {
            matches!(
                &message.body,
                holon::types::MessageBody::Text { text } if text == "external evidence"
            ) && message.authority_class == AuthorityClass::ExternalEvidence
        }))
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn authenticated_webhook_disposition_keeps_low_authority_and_hides_isolated_source(
) -> Result<()> {
    use axum::{body::Body, http::Request};
    use holon::types::{
        MessageEnvelope, Priority, QueueDisposition, QueueDispositionReason, QueueEntryStatus,
    };
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    #[derive(Default)]
    struct Sink(std::sync::Mutex<Vec<(String, Vec<String>)>>);

    #[async_trait::async_trait]
    impl AgentProvider for Sink {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let current_input = request
                .prompt_frame
                .context_blocks
                .iter()
                .filter(|block| block.text.starts_with("## current_input\n"))
                .map(|block| block.text.clone())
                .collect();
            self.0
                .lock()
                .unwrap()
                .push((format!("{request:?}"), current_input));
            StubProvider::new("processed").complete_turn(request).await
        }
    }

    let data = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let config = test_config_with_paths(
        data.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    let token = config.control_token.clone().unwrap();
    init_git_repo(workspace.path())?;
    let sink = Arc::new(Sink::default());
    let host = RuntimeHost::new_with_provider(config, sink.clone())?;
    let (_, gate) = host
        .recover_startup_deferred_observed(&holon::startup::StartupObservation::new())
        .await?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let router = http::router(AppState::for_tcp(host.clone()));
    let request = |authenticate, marker| -> Result<_> {
        let mut builder = Request::post("/api/webhooks/generic/default")
            .header("content-type", "application/json");
        if authenticate {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        Ok(builder.body(Body::from(
            serde_json::json!({ "marker": marker }).to_string(),
        ))?)
    };
    let unauthenticated = "unauthenticated-fixture-marker";
    let denied = router
        .clone()
        .oneshot(request(false, unauthenticated)?)
        .await?;
    assert_eq!(denied.status(), axum::http::StatusCode::UNAUTHORIZED);
    assert!(runtime.storage().read_recent_messages(10)?.is_empty());

    let intact = "webhook-degraded-fixture-marker";
    let isolated = "webhook-isolated-fixture-marker";
    let other_owner = "fixture-other-owner";
    let db = host.runtime_db();
    let mut cases = Vec::new();
    for (marker, foreign) in [(intact, false), (isolated, true)] {
        let response = router.clone().oneshot(request(true, marker)?).await?;
        assert!(response.status().is_success());
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await?;
        let response: serde_json::Value = serde_json::from_slice(&bytes)?;
        let id = response["message_id"].as_str().unwrap();
        let mut original = runtime.storage().read_message_by_id(id)?.unwrap();
        assert_eq!(original.kind, MessageKind::WebhookEvent);
        assert_eq!(original.authority_class, AuthorityClass::IntegrationSignal);
        assert_eq!(
            original.admission_context,
            Some(AdmissionContext::PublicUnauthenticated)
        );
        assert_eq!(
            original.delivery_surface,
            Some(MessageDeliverySurface::HttpWebhook)
        );
        assert_eq!(original.priority, Priority::Normal);
        assert_eq!(
            original.body,
            MessageBody::Json {
                value: serde_json::json!({ "marker": marker })
            }
        );

        // The real route cannot set canonical links. Model a retained
        // historical link after admission, with a matching body hash.
        original.task_id = Some("fixture-missing-optional-task".into());
        let payload = serde_json::to_string(&original)?;
        let hash = format!("sha256:{:x}", Sha256::digest(payload.as_bytes()));
        db.transaction(|tx| {
            let owner = if foreign { other_owner } else { "default" };
            assert_eq!(
                tx.execute(
                    "UPDATE messages SET payload_json=?1, content_hash=?2, agent_id=?3
                 WHERE evidence_id=?4 AND agent_id='default'",
                    rusqlite::params![payload, hash, owner, id],
                )?,
                1
            );
            Ok(())
        })?;
        let tail_text = format!("healthy tail {}", cases.len());
        let tail = runtime
            .enqueue(MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: tail_text.clone(),
                },
            ))
            .await?;
        cases.push((original, tail.id, foreign, tail_text));
    }
    gate.release();
    wait_until(|| {
        for (_, tail, _, _) in &cases {
            if !db
                .queue_entries()
                .latest(tail)?
                .is_some_and(|entry| entry.status == QueueEntryStatus::Processed)
            {
                return Ok(false);
            }
        }
        Ok(true)
    })
    .await?;

    let page = db
        .queue_dispositions("default", &Default::default())?
        .unwrap();
    assert_eq!(page.entries.len(), 2);
    for (original, _, foreign, _) in &cases {
        let (status, disposition, reason) = if *foreign {
            (
                QueueEntryStatus::Quarantined,
                QueueDisposition::DeadLettered,
                QueueDispositionReason::SourceAgentMismatch,
            )
        } else {
            assert_eq!(
                runtime.storage().read_message_by_id(&original.id)?,
                Some(original.clone())
            );
            (
                QueueEntryStatus::Processed,
                QueueDisposition::Degraded,
                QueueDispositionReason::LinkedTargetMissing,
            )
        };
        assert_eq!(
            db.queue_entries().latest(&original.id)?.unwrap().status,
            status
        );
        let mut entries = page
            .entries
            .iter()
            .filter(|row| row.decision.message_id == original.id);
        let audit = &entries.next().unwrap().decision;
        assert!(entries.next().is_none());
        assert_eq!(audit.disposition, disposition);
        assert_eq!(audit.reason_code, reason);
    }
    let audits = format!("{:?}", page.entries);
    let requests = sink.0.lock().unwrap();
    // The degraded webhook head reenters the model exactly once at its
    // original low authority, plus the two healthy operator tails; the
    // quarantined foreign-owner source never reenters.
    assert_eq!(
        requests.len(),
        3,
        "the degraded head reenters once plus the two healthy tails",
    );
    // Historical context may legitimately mention earlier inputs. Assert
    // order, uniqueness and authority in the current-input block instead.
    // Single inputs use a bracketed header; input batches carry JSON provenance.
    let expected = [
        (
            intact,
            cases[0].0.id.as_str(),
            AuthorityClass::IntegrationSignal,
            MessageKind::WebhookEvent,
        ),
        (
            cases[0].3.as_str(),
            cases[0].1.as_str(),
            AuthorityClass::OperatorInstruction,
            MessageKind::OperatorPrompt,
        ),
        (
            cases[1].3.as_str(),
            cases[1].1.as_str(),
            AuthorityClass::OperatorInstruction,
            MessageKind::OperatorPrompt,
        ),
    ];
    for ((_, blocks), (marker, id, authority, kind)) in requests.iter().zip(&expected) {
        let [input] = blocks.as_slice() else {
            panic!("each request must contain one current-input block");
        };
        assert_eq!(input.matches(*marker).count(), 1);
        let content = input.strip_prefix("## current_input\n").unwrap();
        let content = if *kind == MessageKind::WebhookEvent {
            let (notice, body) = content.split_once("\n\n").unwrap();
            assert!(notice.starts_with("Runtime notice: structured_link_unavailable "));
            body
        } else {
            content
        };
        let authority = serde_json::to_value(authority)?;
        if let Some(single) = content.strip_prefix("Current input:\n- ") {
            let header = single.lines().next().unwrap();
            let authority = authority.as_str().unwrap();
            assert!(header.contains(&format!("[{authority}][{kind:?}][message_id={id}]")));
        } else {
            assert!(content.starts_with("Current input batch ("));
            let mut rows = content
                .lines()
                .filter_map(|line| line.strip_prefix("  provenance: "));
            let provenance: serde_json::Value = serde_json::from_str(rows.next().unwrap())?;
            assert!(rows.next().is_none(), "each request admits one input");
            assert_eq!(provenance["id"], *id);
            assert_eq!(provenance["authority_class"], authority);
            assert_eq!(provenance["kind"], serde_json::to_value(kind)?);
        }
        for (other, _, _, _) in &expected {
            if other != marker {
                assert!(!input.contains(*other));
            }
        }
    }
    for forbidden in [isolated, other_owner, unauthenticated] {
        assert!(!audits.contains(forbidden));
        assert!(requests
            .iter()
            .all(|(request, _)| !request.contains(forbidden)));
    }
    assert!(!audits.contains(intact));
    Ok(())
}

pub async fn generic_webhook_requires_bearer_token_when_configured() -> Result<()> {
    let config = test_config_with_paths(
        tempdir().unwrap().keep(),
        tempdir().unwrap().keep(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    let (host, base, server) = spawn_server_with_config(config).await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let denied = client
        .post(format!("{base}/api/webhooks/generic/default"))
        .json(&serde_json::json!({ "status": "opened" }))
        .send()
        .await?;
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
    let denied_payload: serde_json::Value = denied.json().await?;
    assert_eq!(denied_payload["ok"], false);
    assert!(runtime.storage().read_recent_messages(10)?.is_empty());

    let allowed = client
        .post(format!("{base}/api/webhooks/generic/default"))
        .bearer_auth("secret")
        .json(&serde_json::json!({ "status": "opened" }))
        .send()
        .await?;
    assert!(allowed.status().is_success());

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(messages.iter().any(|message| {
            message.kind == MessageKind::WebhookEvent
                && message.delivery_surface == Some(MessageDeliverySurface::HttpWebhook)
                && message.admission_context == Some(AdmissionContext::PublicUnauthenticated)
                && message.authority_class == AuthorityClass::IntegrationSignal
        }))
    })
    .await?;

    server.abort();
    Ok(())
}
