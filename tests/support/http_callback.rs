// HTTP callback route integration tests (deprecated /api/callbacks/wake alias routed through Event Inbox).

#![allow(dead_code, unused_imports)]

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use anyhow::{Context, Result};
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
        ExternalTriggerScope, ExternalTriggerStatus, MessageBody, MessageDeliverySurface,
        MessageKind, MessageOrigin, OperatorDeliveryStatus, TodoItem, TodoItemState, WorkItemState,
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
    attach_default_workspace, callback_path, callback_token, connect_addr, git, init_git_repo,
    spawn_delivery_callback, spawn_server, spawn_server_for_host, spawn_server_with_config,
    spawn_server_with_runtime_config, tempdir, test_config, test_config_with_paths, wait_until,
    wait_until_async, DeliveryCallbackRecord,
};

pub async fn callback_enqueue_message_repeats_until_cancelled() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let callback_work = holon::types::WorkItemRecord::new(
        "default",
        "keep callback watch anchored",
        WorkItemState::Open,
    );
    runtime.storage().append_work_item(&callback_work)?;
    let capability = runtime
        .create_external_trigger(
            "wait for CI callback".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::EnqueueMessage,
            None,
            None,
        )
        .await?;
    assert_eq!(capability.delivery_mode, CallbackDeliveryMode::WakeHint);
    assert!(capability.trigger_url.contains("/callbacks/wake/"));
    let callback_path = callback_path(&capability.trigger_url);
    let client = reqwest::Client::new();

    let first = client
        .post(format!("{base}{callback_path}"))
        .json(&serde_json::json!({ "status": "checks_passed" }))
        .send()
        .await?;
    assert_eq!(first.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(
        first
            .headers()
            .get("deprecation")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let first_payload: serde_json::Value = first.json().await?;
    assert_eq!(first_payload["ok"], true);
    assert_eq!(first_payload["disposition"], "inserted");
    assert!(first_payload["entry_id"].is_string());

    let second = client
        .post(format!("{base}{callback_path}"))
        .body("review approved")
        .header("content-type", "text/plain")
        .send()
        .await?;
    assert_eq!(second.status(), reqwest::StatusCode::ACCEPTED);
    let second_payload: serde_json::Value = second.json().await?;
    assert_eq!(second_payload["disposition"], "inserted");

    let inbox_status = host
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(inbox_status.unread_count, 2);

    let messages = runtime.storage().read_recent_messages(20)?;
    assert!(messages
        .iter()
        .all(|message| message.kind != MessageKind::CallbackEvent));

    runtime
        .revoke_external_trigger(&capability.external_trigger_id)
        .await?;
    let revoked = client
        .post(format!("{base}{callback_path}"))
        .body("should fail")
        .header("content-type", "text/plain")
        .send()
        .await?;
    assert_eq!(revoked.status(), reqwest::StatusCode::FORBIDDEN);

    let descriptors = runtime.latest_external_triggers().await?;
    let descriptor = descriptors
        .iter()
        .find(|item| item.external_trigger_id == capability.external_trigger_id)
        .expect("revoked external trigger descriptor");
    assert_eq!(descriptor.status, ExternalTriggerStatus::Revoked);

    server.abort();
    Ok(())
}

pub async fn callback_wake_hint_routes_through_wake_hint() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    host.spawn_inbox_wake_bridge();
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    wait_until(|| {
        Ok(runtime
            .storage()
            .read_agent()?
            .map(|agent| agent.status == holon::types::AgentStatus::Asleep)
            .unwrap_or(false))
    })
    .await?;

    let capability = runtime
        .create_external_trigger(
            "wake when PR changes".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await?;
    assert!(capability.trigger_url.contains("/callbacks/wake/"));
    let callback_path = callback_path(&capability.trigger_url);

    let response = client
        .post(format!("{base}{callback_path}"))
        .json(&serde_json::json!({
            "notification_type": "pr_changed",
            "repo": "holon"
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(
        response
            .headers()
            .get("deprecation")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["disposition"], "inserted");

    wait_until(|| {
        let briefs = runtime.storage().read_recent_briefs(10)?;
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(briefs
            .iter()
            .any(|brief| brief.text.contains("route result"))
            && messages
                .iter()
                .any(|message| message.kind == MessageKind::SystemTick)
            && messages
                .iter()
                .all(|message| message.kind != MessageKind::CallbackEvent))
    })
    .await?;

    let status = host
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(status.unread_count, 1);

    server.abort();
    Ok(())
}

pub async fn callback_capability_routes_only_to_owning_agent() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    host.spawn_inbox_wake_bridge();
    let _default_runtime = host.default_runtime().await?;
    host.create_named_agent("alpha", None).await?;
    let alpha_runtime = host.get_operator_agent("alpha").await?;
    let client = reqwest::Client::new();

    wait_until(|| {
        Ok(alpha_runtime
            .storage()
            .read_agent()?
            .map(|agent| agent.status == AgentStatus::Asleep)
            .unwrap_or(false))
    })
    .await?;

    let capability = alpha_runtime
        .create_external_trigger(
            "wake alpha when PR changes".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await?;
    let callback_path = callback_path(&capability.trigger_url);

    let response = client
        .post(format!("{base}{callback_path}"))
        .json(&serde_json::json!({
            "notification_type": "pr_changed",
            "repo": "holon"
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);

    let alpha_status = host.with_inbox(|store| store.agent_status("alpha")).await?;
    let default_status = host
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(alpha_status.unread_count, 1);
    assert_eq!(default_status.unread_count, 0);

    wait_until(|| {
        let messages = alpha_runtime.storage().read_recent_messages(10)?;
        Ok(messages
            .iter()
            .any(|message| message.kind == MessageKind::SystemTick))
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn callback_wake_hint_rejects_stopped_public_agent_without_side_effects() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let capability = runtime
        .create_external_trigger(
            "wake when PR changes".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await?;
    let callback_path = callback_path(&capability.trigger_url);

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
        .post(format!("{base}{callback_path}"))
        .json(&serde_json::json!({
            "notification_type": "pr_changed",
            "repo": "holon"
        }))
        .send()
        .await?;
    // After stop, the external trigger is revoked, so the token is no
    // longer valid and the callback is rejected at the token level.
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);

    let status = host
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(status.unread_count, 0);

    let events = runtime.storage().read_recent_events(20)?;
    assert!(!events.iter().any(|event| event.kind == "wake_requested"));
    assert!(!events
        .iter()
        .any(|event| event.kind == "system_tick_emitted"));

    server.abort();
    Ok(())
}

pub async fn unknown_callback_token_is_rejected() -> Result<()> {
    let (_host, base, server) = spawn_server().await?;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{base}/api/callbacks/wake/not-a-real-token"))
        .json(&serde_json::json!({ "hello": "world" }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);

    // Retired legacy routes must no longer be mounted.
    let enqueue = client
        .post(format!("{base}/api/callbacks/enqueue/not-a-real-token"))
        .json(&serde_json::json!({ "hello": "world" }))
        .send()
        .await?;
    assert_eq!(enqueue.status(), reqwest::StatusCode::NOT_FOUND);

    let generic = client
        .post(format!("{base}/api/webhooks/generic/default"))
        .json(&serde_json::json!({ "hello": "world" }))
        .send()
        .await?;
    assert_eq!(generic.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    Ok(())
}

pub async fn callback_wake_alias_accepts_inbox_webhook_tokens_directly() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    host.spawn_inbox_wake_bridge();
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let ensured: serde_json::Value = client
        .post(format!(
            "{base}/api/control/agents/default/inbox/webhooks/ensure"
        ))
        .json(&serde_json::json!({ "name": "ci-hook", "quiet_window_ms": 0 }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let webhook_url = ensured["webhook_url"]
        .as_str()
        .context("webhook_url missing")?;
    let token = webhook_url
        .rsplit('/')
        .next()
        .context("webhook token missing")?;

    let response = client
        .post(format!("{base}/api/callbacks/wake/{token}"))
        .header("x-holon-event", "ci.finished")
        .json(&serde_json::json!({ "conclusion": "success" }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(
        response
            .headers()
            .get("deprecation")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["disposition"], "inserted");
    assert_eq!(payload["binding_id"], ensured["binding_id"]);

    let status = host
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(status.unread_count, 1);

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(messages
            .iter()
            .any(|message| message.kind == MessageKind::SystemTick))
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn wake_callback_without_content_type_accepts_binary_body() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    host.spawn_inbox_wake_bridge();
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    wait_until(|| {
        Ok(runtime
            .storage()
            .read_agent()?
            .map(|agent| agent.status == holon::types::AgentStatus::Asleep)
            .unwrap_or(false))
    })
    .await?;

    let capability = runtime
        .create_external_trigger(
            "wake when binary payload arrives".into(),
            "agentinbox".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await?;
    let callback_path = callback_path(&capability.trigger_url);

    let response = client
        .post(format!("{base}{callback_path}"))
        .body(vec![0_u8, 159, 255, 42])
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);

    let status = host
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(status.unread_count, 1);

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(messages
            .iter()
            .any(|message| message.kind == MessageKind::SystemTick))
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn callback_enqueue_rejects_stopped_public_agent_after_restart() -> Result<()> {
    let data_dir = tempdir()?.keep();
    let workspace_dir = tempdir()?.keep();
    std::fs::create_dir_all(&workspace_dir)?;
    init_git_repo(&workspace_dir)?;

    let config = test_config_with_paths(
        data_dir,
        workspace_dir,
        "127.0.0.1:0".into(),
        ControlAuthMode::Auto,
    );
    let host = RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(StubProvider::new("route result")),
    )?;
    let runtime = host.default_runtime().await?;
    let callback_work = holon::types::WorkItemRecord::new(
        "default",
        "keep public callback watch anchored",
        WorkItemState::Open,
    );
    runtime.storage().append_work_item(&callback_work)?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = reqwest::Client::new();

    let capability = runtime
        .create_external_trigger(
            "wait for CI callback".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::EnqueueMessage,
            None,
            None,
        )
        .await?;
    let callback_path = callback_path(&capability.trigger_url);

    let first = client
        .post(format!("{base}{callback_path}"))
        .json(&serde_json::json!({ "status": "checks_passed" }))
        .send()
        .await?;
    assert_eq!(first.status(), reqwest::StatusCode::ACCEPTED);
    let first_payload: serde_json::Value = first.json().await?;
    assert_eq!(first_payload["disposition"], "inserted");

    let status_before = host
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(status_before.unread_count, 1);

    let runtime = host.default_runtime().await?;
    server.abort();
    runtime.control(holon::types::ControlAction::Stop).await?;
    wait_until(|| {
        Ok(runtime
            .storage()
            .read_agent()?
            .map(|agent| agent.status == holon::types::AgentStatus::Stopped)
            .unwrap_or(false))
    })
    .await
    .with_context(|| {
        format!(
            "Stop did not publish durable Stopped state; observed status: {:?}",
            runtime
                .storage()
                .read_agent()
                .map(|agent| agent.map(|agent| agent.status))
        )
    })?;
    host.shutdown().await?;
    drop(runtime);
    drop(host);

    let host2 =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("route result")))?;
    let runtime2 = host2.default_runtime().await?;
    let (base2, server2) = spawn_server_for_host(host2.clone()).await?;

    let descriptors = runtime2.latest_external_triggers().await?;
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].status, ExternalTriggerStatus::Revoked);

    let second = client
        .post(format!("{base2}{callback_path}"))
        .json(&serde_json::json!({ "status": "still_works" }))
        .send()
        .await?;
    // After stop, the external trigger is revoked, so the token is no
    // longer valid and the callback is rejected at the token level.
    assert_eq!(second.status(), reqwest::StatusCode::FORBIDDEN);

    let status_after = host2
        .with_inbox(|store| store.agent_status("default"))
        .await?;
    assert_eq!(status_after.unread_count, 1);

    server2.abort();
    Ok(())
}
