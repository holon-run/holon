// HTTP control route integration tests.

#![allow(dead_code, unused_imports)]

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use anyhow::Result;
use async_trait::async_trait;
use axum::Router;
use holon::{
    client::{LocalClient, LocalHttpError},
    config::{load_persisted_config_at, ApiCorsConfigFile, AppConfig, ControlAuthMode},
    daemon::RuntimeServiceHandle,
    host::RuntimeHost,
    http::{self, AppState},
    provider::{
        AgentProvider, ModelBlock, ProviderTurnRequest, ProviderTurnResponse, StubProvider,
    },
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    types::{
        AdmissionContext, AgentBootstrapStatus, AgentState, AgentStatus, AuthorityClass, BriefKind,
        BriefRecord, CallbackDeliveryMode, CommandTaskSpec, ContinuationClass, ControlAction,
        MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TodoItem, TodoItemState, TurnNoBriefReason, TurnRecord, TurnTerminalKind,
        TurnTerminalSummary, WorkItemState,
    },
};
use reqwest::Client;
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::Semaphore;
use tokio::time::{sleep, Duration, Instant};

use super::ready_observer_get;
use super::runtime_helpers::wait_until_async_for;
use super::{
    attach_default_workspace, connect_addr, get_ready_observer_response, git, init_git_repo,
    spawn_server, spawn_server_for_host, spawn_server_with_config,
    spawn_server_with_runtime_config, spawn_unix_server, tempdir, test_config,
    test_config_with_paths, test_work_item, unix_request, wait_until, RuntimeFailureProvider,
    TestConfigBuilder, TestServerHandle,
};

mod inbox;
pub use inbox::{
    inbox_reads_and_acks_owner_scoped_ledger,
    inbox_requires_control_auth_and_valid_self_declarations,
};

mod inbox_webhook;
pub use inbox_webhook::{
    inbox_webhook_agent_deletion_purges_ledger, inbox_webhook_burst_and_bridge_merge_e2e,
    inbox_webhook_contract_roundtrip, inbox_webhook_control_caller_authorization_is_fail_closed,
    inbox_webhook_unread_backpressure_contract, inbox_webhook_uses_mounted_payload_limit,
};

pub async fn control_prompt_is_open_on_loopback_auto_without_token() -> Result<()> {
    let (_host, base, server) = spawn_server().await?;
    let client = reqwest::Client::new();
    let response = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert!(response.status().is_success());
    server.abort();
    Ok(())
}

pub async fn control_prompt_requires_configured_token_on_loopback_auto() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();

    let denied = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);

    let allowed = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .bearer_auth("secret")
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert!(allowed.status().is_success());

    server.abort();
    Ok(())
}

async fn wait_for_job_terminal(
    client: &Client,
    base: &str,
    job_id: &str,
) -> Result<serde_json::Value> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let job: serde_json::Value = client
            .get(format!("{base}/api/jobs/{job_id}"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let status = job["job"]["status"].as_str().unwrap_or("unknown");
        if status == "completed" || status == "failed" {
            return Ok(job["job"].clone());
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "bootstrap job did not reach a terminal state in time"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn assert_creation_bootstrap_ready(
    client: &Client,
    base: &str,
    created: &serde_json::Value,
) -> Result<()> {
    assert_eq!(created["receipt"]["stage"], "provisioning", "{created}");
    let job_id = created["receipt"]["job_id"]
        .as_str()
        .expect("provisioning receipt carries a job id");
    let job = wait_for_job_terminal(client, base, job_id).await?;
    assert_eq!(job["status"], "completed", "{job}");
    assert_eq!(
        job["result"]["agent_id"], created["identity"]["agent_id"],
        "{job}"
    );
    assert_eq!(
        job["result"]["bootstrap"]["status"],
        serde_json::to_value(AgentBootstrapStatus::Ready)?,
        "{job}"
    );
    Ok(())
}

async fn assert_creation_audit(
    host: &RuntimeHost,
    base: &str,
    created: &serde_json::Value,
    loaded: bool,
) -> Result<()> {
    let agent_id = created["identity"]["agent_id"].as_str().unwrap();
    assert_eq!(host.has_runtime_entry_for_fixture(agent_id).await, loaded);
    let response = Client::new()
        .get(format!(
            "{base}/api/agents/{agent_id}/events?limit=512&order=asc"
        ))
        .send()
        .await?;
    let status = response.status();
    let page: serde_json::Value = response.json().await?;
    assert_eq!(status, reqwest::StatusCode::OK, "{page}");
    let events = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "agent_created")
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 1, "{page}");
    assert_eq!(events[0]["payload"]["target_agent_id"], agent_id);
    assert_eq!(
        events[0]["payload"]["receipt_id"],
        created["receipt"]["receipt_id"]
    );
    assert_eq!(
        events[0]["payload"]["bootstrap"],
        created["receipt"]["bootstrap"]
    );
    assert_eq!(host.has_runtime_entry_for_fixture(agent_id).await, loaded);
    Ok(())
}

pub async fn control_agent_create_qualifies_loaded_creation_audit() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();
    let response = client
        .post(format!("{base}/api/control/agents/audited/create"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    let created: serde_json::Value = response.json().await?;
    assert_creation_bootstrap_ready(&client, &base, &created).await?;
    assert_creation_audit(&host, &base, &created, true).await?;
    server.abort();
    Ok(())
}

pub async fn control_agent_create_forwards_one_time_response_language_hint() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    let response = client
        .post(format!("{base}/api/control/agents/locale-hint/create"))
        .json(&serde_json::json!({ "initial_response_language": "zh_CN.UTF-8" }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    let created: serde_json::Value = response.json().await?;
    assert_creation_bootstrap_ready(&client, &base, &created).await?;

    let agent_id = created["identity"]["agent_id"].as_str().unwrap();
    let runtime = host
        .get_public_agent(agent_id)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let messages = runtime.storage().read_recent_messages(10)?;
    let bootstrap = messages
        .iter()
        .find(|message| message.id == format!("agent_bootstrap_message:{agent_id}:1"))
        .expect("default bootstrap should enqueue one initialization message");
    let MessageBody::Text { text } = &bootstrap.body else {
        panic!("bootstrap message must carry text");
    };
    assert!(
        text.contains("Respond in zh-CN for this first reply"),
        "the HTTP creation hint should normalize into the bootstrap instruction: {text}"
    );
    assert!(
        !text.contains("Choose the user's most likely language"),
        "the fallback language guidance must yield to the HTTP hint: {text}"
    );

    server.abort();
    Ok(())
}

pub async fn control_agent_create_rejects_invalid_execution_drivers() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let client = Client::new();
    for body in [
        serde_json::json!({"execution_driver": {"kind": "unknown"}}),
        serde_json::json!({"execution_driver": {"kind": "native", "harness_profile": "custom"}}),
        serde_json::json!({"execution_driver": {"kind": "native", "role": "reviewer"}}),
        serde_json::json!({"execution_driver": {"kind": "native"}, "acp_model": "model-a"}),
        serde_json::json!({"acp_model": "model-a"}),
    ] {
        let response = client
            .post(format!("{base}/api/control/agents/invalid-driver/create"))
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let error: serde_json::Value = response.json().await?;
        assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}: {error}");
        assert!(error["code"].is_string(), "{error}");
    }
    assert!(host
        .runtime_db()
        .agent_bootstraps()
        .latest("invalid-driver")?
        .is_none());
    server.abort();
    Ok(())
}

pub async fn control_agent_create_forwards_explicit_and_template_acp_settings() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let template_dir = host
        .config()
        .home_dir
        .join(".agents/agent_templates/acp-helper");
    std::fs::create_dir_all(&template_dir)?;
    std::fs::write(template_dir.join("AGENTS.md"), "# ACP helper\n")?;
    std::fs::write(
        template_dir.join("template.toml"),
        r#"schema = "holon.agent_template.v1"
id = "acp-helper"
name = "ACP helper"
[execution]
driver = "acp"
harness_profile = "http-fixture"
role = "reviewer"
"#,
    )?;
    let (base, server) = spawn_server_for_host(host).await?;
    let client = Client::new();
    let driver = serde_json::json!({
        "kind": "acp", "harness_profile": "http-fixture", "role": "reviewer"
    });
    for (id, body) in [
        (
            "explicit-driver",
            serde_json::json!({"execution_driver": driver, "acp_model": "model-a"}),
        ),
        (
            "template-driver",
            serde_json::json!({"template": "acp-helper", "acp_model": "model-a"}),
        ),
    ] {
        let response = client
            .post(format!("{base}/api/control/agents/{id}/create"))
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let created: serde_json::Value = response.json().await?;
        assert_eq!(status, reqwest::StatusCode::ACCEPTED, "{created}");
        assert_creation_bootstrap_ready(&client, &base, &created).await?;
        let snapshot: serde_json::Value = client
            .get(format!("{base}/api/agents/{id}/state"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let agent = &snapshot["agent"];
        assert_eq!(agent["execution_driver"], driver, "{id}");
        assert_eq!(
            agent["agent"]["acp_model"]["requested_model"], "model-a",
            "{id}"
        );
    }
    server.abort();
    Ok(())
}

pub async fn control_agent_create_returns_degraded_receipt_and_repairs() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    let create = client
        .post(format!("{base}/api/control/agents/repair-me/create"))
        .json(&serde_json::json!({ "template": "late" }))
        .send()
        .await?;
    assert_eq!(create.status(), reqwest::StatusCode::ACCEPTED);
    let created: serde_json::Value = create.json().await?;
    assert_eq!(created["receipt"]["stage"], "provisioning");
    let create_job_id = created["receipt"]["job_id"]
        .as_str()
        .expect("provisioning receipt carries a job id")
        .to_string();
    assert_eq!(created["identity"]["agent_id"], "repair-me");
    assert_creation_audit(&host, &base, &created, false).await?;

    // The template does not exist yet: the background reconcile finishes with
    // a degraded bootstrap instead of tying the create request to the install.
    let create_job = wait_for_job_terminal(&client, &base, &create_job_id).await?;
    assert_eq!(create_job["status"], "completed");
    assert_eq!(
        create_job["result"]["bootstrap"]["status"],
        serde_json::to_value(AgentBootstrapStatus::Degraded)?
    );

    let template_dir = host.config().home_dir.join(".agents/agent_templates/late");
    std::fs::create_dir_all(&template_dir)?;
    std::fs::write(template_dir.join("AGENTS.md"), "# Repaired\n")?;

    let repaired = client
        .post(format!("{base}/api/control/agents/repair-me/repair"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(repaired.status(), reqwest::StatusCode::ACCEPTED);
    let repaired: serde_json::Value = repaired.json().await?;
    assert_eq!(repaired["ok"], serde_json::json!(true));
    assert_eq!(
        repaired["detail"]["bootstrap"]["status"],
        serde_json::to_value(AgentBootstrapStatus::Degraded)?
    );
    let repair_job_id = repaired["job_id"]
        .as_str()
        .expect("repair job id")
        .to_string();

    let repair_job = wait_for_job_terminal(&client, &base, &repair_job_id).await?;
    assert_eq!(repair_job["status"], "completed");
    assert_eq!(
        repair_job["result"]["bootstrap"]["status"],
        serde_json::to_value(AgentBootstrapStatus::Ready)?
    );
    let detail: serde_json::Value = client
        .get(format!("{base}/api/control/agents/repair-me/detail"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        detail["bootstrap"]["status"],
        serde_json::to_value(AgentBootstrapStatus::Ready)?
    );
    assert_eq!(detail["identity"]["agent_id"], "repair-me");
    assert_creation_audit(&host, &base, &created, true).await?;

    server.abort();
    Ok(())
}

pub async fn control_agent_delete_fences_runtime_and_is_idempotent() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("delete-me", None).await?;
    let loaded = host.get_or_create_agent("delete-me").await?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    // Legacy `cascade_private_children` request field remains accepted as a
    // serde alias for `cascade_supervised_children` (#5183).
    let first = client
        .delete(format!("{base}/api/control/agents/delete-me"))
        .json(&serde_json::json!({ "cascade_private_children": true }))
        .send()
        .await?;
    assert_eq!(first.status(), reqwest::StatusCode::OK);
    let first_payload: serde_json::Value = first.json().await?;
    assert_eq!(first_payload["created"], true);
    assert_eq!(first_payload["identity"]["status"], "deleting");
    assert_eq!(first_payload["job"]["cascade_supervised_children"], true);
    let deletion_id = first_payload["job"]["deletion_id"]
        .as_str()
        .expect("deletion id")
        .to_string();

    let second: serde_json::Value = client
        .delete(format!("{base}/api/control/agents/delete-me"))
        .json(&serde_json::json!({}))
        .send()
        .await?
        .json()
        .await?;
    let expected_deletion_id = if second["created"] == true {
        // The inline coordinator may complete the original deletion before the
        // retry arrives. In that case the retry starts the documented cleanup
        // repair path instead of returning the completed delete-mode job.
        assert_eq!(second["job"]["mode"], "cleanup_repair");
        assert_ne!(second["job"]["deletion_id"], deletion_id);
        second["job"]["deletion_id"]
            .as_str()
            .expect("cleanup repair deletion id")
            .to_string()
    } else {
        assert_eq!(second["job"]["deletion_id"], deletion_id);
        deletion_id.clone()
    };

    let prompt = client
        .post(format!("{base}/api/control/agents/delete-me/prompt"))
        .json(&serde_json::json!({ "text": "must be fenced" }))
        .send()
        .await?;
    // The inline deletion coordinator may advance the agent to Deleted before
    // this assertion runs. Both 409 (deleting) and 410 (deleted) indicate the
    // agent is correctly fenced from prompts.
    let prompt_status = prompt.status();
    let prompt_body = prompt.json::<serde_json::Value>().await?;
    assert!(
        prompt_status == reqwest::StatusCode::CONFLICT
            || prompt_status == reqwest::StatusCode::GONE,
        "expected 409 or 410, got {prompt_status}"
    );
    assert!(
        ["agent_deleting", "agent_deleted"].contains(&prompt_body["code"].as_str().unwrap_or(""))
    );

    let status: serde_json::Value = client
        .get(format!("{base}/api/control/agents/delete-me/delete-status"))
        .send()
        .await?
        .json()
        .await?;
    // The inline coordinator may have already completed the deletion.
    assert!(
        ["deleting", "deleted"].contains(&status["identity"]["status"].as_str().unwrap_or("")),
        "expected deleting or deleted, got {:?}",
        status["identity"]["status"]
    );
    assert_eq!(status["job"]["deletion_id"], expected_deletion_id);
    assert!(loaded
        .storage()
        .read_recent_messages(10)?
        .iter()
        .all(|message| !matches!(
            &message.body,
            MessageBody::Text { text } if text == "must be fenced"
        )));

    server.abort();
    Ok(())
}

pub async fn control_agent_delete_archive_is_explicit_and_survives_recreation() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("archive-http", None).await?;
    let old_home = host.config().data_dir.join("agents/archive-http");
    std::fs::write(
        old_home.join("memory/self.md"),
        "explicitly retained memory",
    )?;
    host.spawn_daemon_deletion_coordinator();
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();
    let deleted: serde_json::Value = client
        .delete(format!("{base}/api/control/agents/archive-http"))
        .json(&serde_json::json!({ "archive": true }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let archive = PathBuf::from(
        deleted["job"]["archive_path"]
            .as_str()
            .expect("archive path"),
    );
    assert_eq!(
        archive.parent(),
        Some(host.config().data_dir.join("archives").as_path())
    );
    wait_until_async_for(Duration::from_secs(15), || {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/archive-http/delete-status");
        async move {
            let status: serde_json::Value = client.get(url).send().await?.json().await?;
            Ok(status["job"]["status"] == "completed")
        }
    })
    .await?;
    assert!(!old_home.exists());
    let sealed = std::fs::read(&archive)?;
    assert!(!sealed.is_empty());
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(sealed.as_slice()));
    let mut found_memory = false;
    for entry in tar.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() == Path::new("agent-home/memory/self.md") {
            let mut memory = String::new();
            std::io::Read::read_to_string(&mut entry, &mut memory)?;
            assert_eq!(memory, "explicitly retained memory");
            found_memory = true;
        }
    }
    assert!(found_memory);
    let recreated: serde_json::Value = client
        .post(format!("{base}/api/control/agents/archive-http/create"))
        .json(&serde_json::json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(recreated["identity"]["incarnation"], 2);
    assert_ne!(
        std::fs::read_to_string(old_home.join("memory/self.md")).unwrap_or_default(),
        "explicitly retained memory"
    );
    assert_eq!(std::fs::read(&archive)?, sealed);
    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

pub async fn control_agent_delete_rejects_default_and_reports_unknown() -> Result<()> {
    let (_host, base, server) = spawn_server().await?;
    let client = Client::new();

    let default = client
        .delete(format!("{base}/api/control/agents/default"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(default.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        default.json::<serde_json::Value>().await?["code"],
        "agent_delete_forbidden"
    );

    let unknown = client
        .delete(format!("{base}/api/control/agents/missing-agent"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(unknown.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    Ok(())
}

pub async fn control_agent_recreate_after_completed_deletion_reincarnates() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("reborn-http", None).await?;
    host.get_or_create_agent("reborn-http").await?;
    host.spawn_daemon_deletion_coordinator();
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    let deleted: serde_json::Value = client
        .delete(format!("{base}/api/control/agents/reborn-http"))
        .json(&serde_json::json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(deleted["identity"]["status"], "deleting");

    wait_until_async_for(Duration::from_secs(15), || {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/reborn-http/delete-status");
        async move {
            let status: serde_json::Value = client.get(url).send().await?.json().await?;
            Ok(status["job"]["status"] == serde_json::json!("completed"))
        }
    })
    .await?;

    // While deleted, the detail view still reports the tombstone.
    for path in [
        "/api/agents/reborn-http/state",
        "/api/agents/reborn-http/events?limit=100&order=desc",
    ] {
        let response = client.get(format!("{base}{path}")).send().await?;
        assert_eq!(response.status(), reqwest::StatusCode::GONE, "{path}");
        assert_eq!(response.headers()["cache-control"], "no-store", "{path}");
        assert_eq!(
            response.json::<serde_json::Value>().await?["code"],
            "agent_deleted"
        );
    }
    let gone = client
        .get(format!("{base}/api/control/agents/reborn-http/detail"))
        .send()
        .await?;
    assert_eq!(gone.status(), reqwest::StatusCode::OK);
    assert_eq!(gone.headers()["cache-control"], "no-store");
    assert_eq!(
        gone.json::<serde_json::Value>().await?["identity"]["status"],
        "deleted"
    );

    // Recreating the released id produces a new incarnation.
    let recreated = client
        .post(format!("{base}/api/control/agents/reborn-http/create"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(recreated.status(), reqwest::StatusCode::ACCEPTED);
    let recreated: serde_json::Value = recreated.json().await?;
    assert_eq!(recreated["identity"]["status"], "active");
    assert_eq!(recreated["identity"]["incarnation"], 2);
    assert_eq!(recreated["receipt"]["created"], true);
    assert_creation_bootstrap_ready(&client, &base, &recreated).await?;

    // The new incarnation is a normal live agent: the detail view is active
    // again and carries the incarnation counter.
    let detail = client
        .get(format!("{base}/api/control/agents/reborn-http/detail"))
        .send()
        .await?;
    assert_eq!(detail.status(), reqwest::StatusCode::OK);
    assert_eq!(detail.headers()["cache-control"], "no-store");
    let detail: serde_json::Value = detail.json().await?;
    assert_eq!(detail["identity"]["status"], "active");
    assert_eq!(detail["identity"]["incarnation"], 2);

    for path in [
        "/api/agents/reborn-http/state",
        "/api/agents/reborn-http/events?limit=100&order=desc",
    ] {
        let response = client.get(format!("{base}{path}")).send().await?;
        let status = response.status();
        let cache_control = response.headers().get("cache-control").cloned();
        let body = response.text().await?;
        assert_eq!(status, reqwest::StatusCode::OK, "{path}: {body}");
        assert_eq!(cache_control.unwrap(), "no-store", "{path}");
    }

    // The audit boundary event is recorded for the new incarnation.
    let connection = host.runtime_db().connection()?;
    let recreated_events: i64 = connection.query_row(
        "SELECT COUNT(*) FROM audit_events WHERE kind = 'agent_recreated' AND agent_id = 'reborn-http'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(recreated_events, 1);

    // The re-created incarnation can be deleted again: the stale Completed
    // job row from the first deletion must be replaced instead of tripping
    // the agent_id UNIQUE constraint with a 500.
    let deleted_again: serde_json::Value = client
        .delete(format!("{base}/api/control/agents/reborn-http"))
        .json(&serde_json::json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(deleted_again["identity"]["status"], "deleting");

    wait_until_async_for(Duration::from_secs(15), || {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/reborn-http/delete-status");
        async move {
            let status: serde_json::Value = client.get(url).send().await?.json().await?;
            Ok(status["job"]["status"] == serde_json::json!("completed"))
        }
    })
    .await?;

    // The id can be re-created a third time from the fresh Completed job.
    let third = client
        .post(format!("{base}/api/control/agents/reborn-http/create"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(third.status(), reqwest::StatusCode::ACCEPTED);
    let third: serde_json::Value = third.json().await?;
    assert_eq!(third["identity"]["status"], "active");
    assert_eq!(third["identity"]["incarnation"], 3);
    assert_creation_bootstrap_ready(&client, &base, &third).await?;

    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

pub async fn control_agent_reincarnation_clears_history_and_resets_turn_sequence() -> Result<()> {
    let agent_id = "reborn-turn-sequence";
    let mut config = test_config();
    // Exercise explicit HTTP turns without a default bootstrap introduction
    // racing the prompt for the first turn of each incarnation.
    config.providers.clear();
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(StubProvider::new("fresh incarnation result")),
    )?;
    attach_default_workspace(&host).await?;
    host.create_named_agent(agent_id, None).await?;
    let storage = host.agent_storage(agent_id)?;

    // Old history exceeds one page; deletion must remove it rather than hide
    // new-incarnation turns behind the old sequence.
    for index in 1..=22 {
        let mut turn = TurnRecord::new(agent_id, format!("historical-turn-{index}"), index);
        turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: Some(TurnNoBriefReason::ToolOnlyWait),
            completed_at: turn.created_at,
            duration_ms: 0,
        });
        storage.append_turn(&turn)?;
    }
    let mut old_state = AgentState::new(agent_id);
    old_state.turn_index = 22;
    old_state.total_input_tokens = 1234;
    old_state.total_output_tokens = 5678;
    old_state.total_model_rounds = 22;
    old_state.last_brief_at = Some(chrono::Utc::now());
    storage.write_agent_for_fixture(&old_state)?;
    host.get_or_create_agent(agent_id).await?;
    host.spawn_daemon_deletion_coordinator();
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();
    let conversation_url = format!("{base}/api/agents/{agent_id}/conversation");
    let original: serde_json::Value = client
        .get(&conversation_url)
        .query(&[("limit", "5")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        original["turns"].as_array().expect("history turns").len(),
        5
    );
    assert_eq!(original["turns"][4]["key"]["turn_index"], 22);
    let previous_cursor = original["next_before_cursor"]
        .as_str()
        .expect("history has older turns")
        .to_string();

    for incarnation in [2_u64, 3] {
        let expected_index = 1_u64;
        let deleted: serde_json::Value = client
            .delete(format!("{base}/api/control/agents/{agent_id}"))
            .json(&serde_json::json!({}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(deleted["identity"]["status"], "deleting");
        wait_until_async_for(Duration::from_secs(15), || {
            let client = client.clone();
            let url = format!("{base}/api/control/agents/{agent_id}/delete-status");
            async move {
                let status: serde_json::Value = client
                    .get(url)
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                Ok(status["job"]["status"] == "completed"
                    && status["identity"]["status"] == "deleted")
            }
        })
        .await?;

        let recreated: serde_json::Value = client
            .post(format!("{base}/api/control/agents/{agent_id}/create"))
            .json(&serde_json::json!({}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(recreated["identity"]["status"], "active");
        assert_eq!(recreated["identity"]["incarnation"], incarnation);
        assert_eq!(recreated["receipt"]["created"], true);

        let runtime = host.get_or_create_agent(agent_id).await?;
        let fresh = runtime.storage().read_agent()?.expect("fresh agent state");
        assert_eq!(fresh.pending, 0);
        assert_eq!(runtime.storage().count_messages()?, 0);
        assert_eq!(fresh.total_input_tokens, 0);
        assert_eq!(fresh.total_output_tokens, 0);
        assert_eq!(fresh.total_model_rounds, 0);
        assert!(fresh.last_brief_at.is_none());
        assert!(fresh.last_turn_terminal.is_none());
        assert!(fresh.current_run_id.is_none());
        assert!(fresh.current_turn_id.is_none());
        assert!(fresh.current_work_item_id.is_none());
        assert!(fresh.current_execution_binding.is_none());
        assert_eq!(
            runtime.storage().read_recent_turns(30)?.len() as u64,
            0,
            "reincarnation must not inherit conversation history"
        );

        let stale = client
            .get(&conversation_url)
            .query(&[("limit", "5"), ("before", previous_cursor.as_str())])
            .header("x-holon-expected-incarnation", incarnation.to_string())
            .send()
            .await?;
        assert_eq!(stale.status(), reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(
            stale.json::<serde_json::Value>().await?["code"],
            "conversation_cursor_scope_mismatch"
        );

        // Both new turns must be allocated by the real HTTP/runtime path.
        let prompt_text = format!("new input for incarnation {incarnation}");
        client
            .post(format!("{base}/api/control/agents/{agent_id}/prompt"))
            .json(&serde_json::json!({
                "text": prompt_text,
                "expected_incarnation": incarnation,
            }))
            .send()
            .await?
            .error_for_status()?;
        wait_until(|| {
            let Some(message) = runtime
                .storage()
                .read_recent_messages(30)?
                .into_iter()
                .find(|message| {
                    matches!(&message.body, MessageBody::Text { text } if text == &prompt_text)
                })
            else {
                return Ok(false);
            };
            let turns = runtime.storage().read_recent_turns(30)?;
            let Some(turn) = turns
                .iter()
                .find(|turn| turn.input_message_ids.contains(&message.id))
            else {
                return Ok(false);
            };
            let state = runtime.storage().read_agent()?.expect("live agent state");
            Ok(turn.terminal.is_some()
                && !runtime
                    .storage()
                    .read_briefs_for_turn(&turn.turn_id)?
                    .is_empty()
                && state.pending == 0
                && state
                    .last_turn_terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal.turn_id == turn.turn_id))
        })
        .await?;
        let message = runtime
            .storage()
            .read_recent_messages(30)?
            .into_iter()
            .find(|message| {
                matches!(&message.body, MessageBody::Text { text } if text == &prompt_text)
            })
            .expect("new HTTP prompt persisted");
        let turn = runtime
            .storage()
            .read_recent_turns(30)?
            .into_iter()
            .find(|turn| turn.input_message_ids.contains(&message.id))
            .expect("new prompt assigned to a real turn");
        assert_eq!(
            turn.turn_index, expected_index,
            "new incarnation must start a fresh turn sequence"
        );
        assert_eq!(
            runtime
                .storage()
                .read_agent()?
                .expect("agent state")
                .turn_index,
            expected_index
        );
        let started = runtime
            .storage()
            .read_recent_events(100)?
            .into_iter()
            .find(|event| event.kind == "turn_started" && event.data["message_id"] == message.id)
            .expect("real turn-start event");
        assert_eq!(started.data["turn_index"], expected_index);
        assert_eq!(started.data["turn_id"], turn.turn_id);
        let brief = runtime
            .storage()
            .read_briefs_for_turn(&turn.turn_id)?
            .into_iter()
            .find(|brief| brief.text.contains("fresh incarnation result"))
            .expect("new provider result linked to the turn");
        assert_eq!(brief.turn_index, Some(expected_index));
        assert_eq!(brief.turn_id.as_deref(), Some(turn.turn_id.as_str()));

        let response = client
            .get(&conversation_url)
            .query(&[("limit", "5")])
            .header("x-holon-expected-incarnation", incarnation.to_string())
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(
            response.headers()["x-holon-agent-incarnation"].to_str()?,
            incarnation.to_string()
        );
        let page: serde_json::Value = response.json().await?;
        let turns = page["turns"].as_array().expect("first-page turns");
        assert_eq!(
            turns
                .iter()
                .map(|turn| turn["key"]["turn_index"].as_u64().expect("turn index"))
                .collect::<Vec<_>>(),
            vec![expected_index]
        );
        let visible = turns
            .iter()
            .find(|summary| summary["turn_id"] == turn.turn_id)
            .expect("new turn must be visible on the first page");
        assert!(
            visible["inputs"]
                .as_array()
                .expect("turn inputs")
                .iter()
                .any(|input| input["message_id"] == message.id
                    && input["preview"]
                        .as_str()
                        .is_some_and(|preview| preview.contains(&prompt_text))),
            "new input missing from first-page summary: {visible}"
        );
        assert!(visible["brief_ids"]
            .as_array()
            .expect("turn briefs")
            .iter()
            .any(|id| id == &brief.id));
        assert_eq!(visible["result"]["kind"], "available");
        assert_eq!(visible["execution"]["kind"], "terminal");
        assert_eq!(visible["execution"]["outcome"], "completed");
        let returned: BriefRecord = client
            .get(format!("{base}/api/agents/{agent_id}/briefs/{}", brief.id))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(returned.turn_id, brief.turn_id);
        assert_eq!(returned.text, brief.text);
        assert!(page["next_before_cursor"].is_null());
    }

    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

pub async fn control_agent_create_returns_deletion_incomplete_until_job_completes() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("stuck-delete", None).await?;
    host.get_or_create_agent("stuck-delete").await?;

    // Force a deterministic deletion failure: the agent home becomes a
    // symlink outside the agents root, so the deletion job stays
    // retryable_failed and the id is not released.
    let agents_root = host.config().data_dir.join("agents");
    let home = agents_root.join("stuck-delete");
    let victim = tempdir()?;
    std::fs::write(victim.path().join("sentinel.txt"), "keep me")?;
    std::fs::remove_dir_all(&home)?;
    std::os::unix::fs::symlink(victim.path(), &home)?;

    host.spawn_daemon_deletion_coordinator();
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();
    client
        .delete(format!("{base}/api/control/agents/stuck-delete"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    wait_until_async_for(Duration::from_secs(10), || {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/stuck-delete/delete-status");
        async move {
            let status: serde_json::Value = client.get(url).send().await?.json().await?;
            Ok(status["job"]["status"] == serde_json::json!("retryable_failed"))
        }
    })
    .await?;

    let response = client
        .post(format!("{base}/api/control/agents/stuck-delete/create"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = response.json().await?;
    assert_eq!(body["code"], "deletion_incomplete");
    assert!(victim.path().join("sentinel.txt").exists());

    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

pub async fn control_agent_deletion_abandon_resolves_needs_attention() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let agent_id = "abandon-http";
    host.create_named_agent(agent_id, None).await?;
    let (_, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await?;
    assert!(created);

    // Ambiguous shared-history ownership forces a deterministic stop.
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO work_item_delegations
             (delegation_id, parent_agent_id, parent_work_item_id,
              child_agent_id, child_work_item_id, state,
              created_at, updated_at, payload_json)
             VALUES ('delegation-abandon-http', 'foreign-parent', 'work-1',
                     ?1, 'work-2', 'open', ?2, ?2, '{}')",
            rusqlite::params![job.agent_id, chrono::Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })?;

    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();
    host.spawn_daemon_deletion_coordinator();

    wait_until_async_for(Duration::from_secs(15), || {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/{agent_id}/delete-status");
        async move {
            let status: serde_json::Value = client.get(url).send().await?.json().await?;
            Ok(status["job"]["status"] == serde_json::json!("needs_attention"))
        }
    })
    .await?;

    let status: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/{agent_id}/delete-status"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(status["job"]["failure_kind"], "terminal_invariant");
    assert_eq!(status["job"]["required_input"], "ownership_resolution");
    assert_eq!(status["job"]["attempts"], 1);

    // No declared caller can turn a random registration into a valid
    // disposition or mutate the stopped job before abandonment.
    for caller in [None, Some("other-agent"), Some(agent_id)] {
        let mut request = client.post(format!(
            "{base}/api/control/agents/{agent_id}/deletion/resolve"
        ));
        if let Some(caller) = caller {
            request = request.header("x-holon-caller-agent-id", caller);
        }
        let response = request
            .json(&serde_json::json!({
                "decision": {"quarantine_worktree": {"execution_root_id": "unrelated"}}
            }))
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
        let mut request = client.post(format!(
            "{base}/api/control/agents/{agent_id}/deletion/resolve"
        ));
        if let Some(caller) = caller {
            request = request.header("x-holon-caller-agent-id", caller);
        }
        let response = request
            .json(&serde_json::json!({"decision": {"resume_workspace": {
                "incarnation": 1, "deletion_id": status["job"]["deletion_id"],
                "execution_root_id": "unrelated"
            }}}))
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
        assert!(response.text().await?.contains("workspace_resume"));
    }

    let resolved: serde_json::Value = client
        .post(format!(
            "{base}/api/control/agents/{agent_id}/deletion/resolve"
        ))
        .json(&serde_json::json!({ "decision": "abandon" }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(resolved["identity"]["status"], "active");
    assert_eq!(resolved["job"]["status"], "abandoned");
    assert!(resolved["cleanup"]["completed_phases"].is_array());
    assert_eq!(resolved["cleanup"]["residual_artifacts"], true);

    // A terminal abandoned row must not block a fresh deletion admission.
    let redeleted: serde_json::Value = client
        .delete(format!("{base}/api/control/agents/{agent_id}"))
        .json(&serde_json::json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(redeleted["created"], true);
    assert_ne!(
        redeleted["job"]["deletion_id"],
        status["job"]["deletion_id"]
    );
    assert_eq!(redeleted["job"]["attempts"], 0);

    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

/// #4711: `/api/control/runtime/status` reports live quarantine and needs-attention
/// deletion counts next to the snapshot activity, and
/// `/api/control/agent-deletions` lists needs-attention jobs with the full
/// diagnostic set for operator triage.
pub async fn control_status_and_agent_deletions_list_needs_attention_jobs() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let agent_id = "needs-attention-list";
    host.create_named_agent(agent_id, None).await?;
    let (_, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await?;
    assert!(created);

    // Park the job exactly like the runtime does: diagnostics preserved, no
    // next attempt, never misreported as completed.
    let mut parked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)?
        .expect("parked job fixture");
    parked.park_for_attention(
        holon::types::AgentDeletionFailureKind::RetryBudgetExhausted,
        "fixture exhausted retry budget".into(),
        chrono::Utc::now(),
    );
    host.runtime_db().agent_deletions().update(&parked)?;

    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });
    let base = format!("http://{addr}");
    let client = Client::new();

    let status: serde_json::Value = ready_observer_get(
        client
            .get(format!("{base}/api/control/runtime/status"))
            .bearer_auth("secret"),
    )
    .await?
    .json()
    .await?;
    assert_eq!(
        status["activity"]["needs_attention_deletion_count"],
        serde_json::json!(1)
    );
    assert_eq!(
        status["activity"]["quarantined_agent_count"],
        serde_json::json!(0)
    );
    assert_eq!(status["activity"]["state"], serde_json::json!("idle"));

    let resources = format!("{base}/api/control/agent-deletions/resources");
    for caller in [None, Some("parent"), Some(agent_id)] {
        let mut get = client.get(&resources);
        let mut retry = client.post(&resources).json(&serde_json::json!({
            "deletion_id": job.deletion_id, "incarnation": 1,
            "execution_root_id":"unknown", "expected_version":1
        }));
        if let Some(id) = caller {
            get = get.header("x-holon-caller-agent-id", id);
            retry = retry.header("x-holon-caller-agent-id", id);
        }
        for request in [&get, &retry] {
            assert!(request
                .try_clone()
                .unwrap()
                .send()
                .await?
                .status()
                .is_client_error());
        }
        let items: serde_json::Value = get
            .bearer_auth("secret")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(items, serde_json::json!([]));
        assert_eq!(
            retry.bearer_auth("secret").send().await?.status().as_u16(),
            409
        );
    }
    let list: serde_json::Value = client
        .get(format!("{base}/api/control/agent-deletions"))
        .bearer_auth("secret")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(list["ok"], serde_json::json!(true));
    let deletions = list["deletions"].as_array().expect("deletions array");
    assert_eq!(deletions.len(), 1);
    let entry = &deletions[0];
    assert_eq!(entry["deletion_id"], serde_json::json!(job.deletion_id));
    assert_eq!(entry["agent_id"], serde_json::json!(agent_id));
    assert_eq!(entry["status"], serde_json::json!("needs_attention"));
    assert!(entry["phase"].is_string());
    assert!(entry["attempts"].is_number());
    assert_eq!(
        entry["failure_kind"],
        serde_json::json!("retry_budget_exhausted")
    );
    assert_eq!(
        entry["last_error"],
        serde_json::json!("fixture exhausted retry budget")
    );
    assert!(entry["required_input"].is_string());

    // The explicit filter is accepted; widening values are rejected.
    let filtered = client
        .get(format!(
            "{base}/api/control/agent-deletions?status=needs_attention"
        ))
        .bearer_auth("secret")
        .send()
        .await?;
    assert!(filtered.status().is_success());
    let rejected = client
        .get(format!(
            "{base}/api/control/agent-deletions?status=completed"
        ))
        .bearer_auth("secret")
        .send()
        .await?;
    assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);

    server.abort();
    Ok(())
}

/// States that no longer admit an abandonment must surface as typed 409
/// conflicts. Losing the deletable precondition is a caller-visible state
/// conflict, never a 500 `runtime_error` that hides a real server fault.
pub async fn control_agent_deletion_resolve_rejects_unresolvable_states() -> Result<()> {
    async fn resolve_abandon(client: &Client, base: &str, agent_id: &str) -> Result<()> {
        let response = client
            .post(format!(
                "{base}/api/control/agents/{agent_id}/deletion/resolve"
            ))
            .json(&serde_json::json!({ "decision": "abandon" }))
            .send()
            .await?;
        assert_eq!(
            response.status(),
            reqwest::StatusCode::CONFLICT,
            "resolve abandon for {agent_id} must be a typed conflict"
        );
        let body: serde_json::Value = response.json().await?;
        assert_eq!(body["code"], "agent_delete_forbidden", "body: {body}");
        assert_ne!(body["code"], "runtime_error", "body: {body}");
        Ok(())
    }

    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    // 1) The identity is still deleting, but its job row is gone.
    host.create_named_agent("abandon-no-job", None).await?;
    let (_, _, created) = host
        .begin_public_agent_deletion("abandon-no-job", false, "operator")
        .await?;
    assert!(created);
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_deletion_jobs WHERE agent_id = ?1",
            ["abandon-no-job"],
        )?;
        Ok(())
    })?;
    resolve_abandon(&client, &base, "abandon-no-job").await?;

    // 2) The job is still non-terminal (pending), not needs_attention.
    host.create_named_agent("abandon-pending", None).await?;
    let (_, _, created) = host
        .begin_public_agent_deletion("abandon-pending", false, "operator")
        .await?;
    assert!(created);
    let status: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/abandon-pending/delete-status"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(status["job"]["status"], serde_json::json!("pending"));
    resolve_abandon(&client, &base, "abandon-pending").await?;

    // 3) A completed deletion is terminal and cannot be re-resolved.
    host.create_named_agent("abandon-completed", None).await?;
    host.get_or_create_agent("abandon-completed").await?;
    host.spawn_daemon_deletion_coordinator();
    client
        .delete(format!("{base}/api/control/agents/abandon-completed"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    wait_until_async_for(Duration::from_secs(20), || {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/abandon-completed/delete-status");
        async move {
            let status: serde_json::Value = client.get(url).send().await?.json().await?;
            Ok(status["job"]["status"] == serde_json::json!("completed"))
        }
    })
    .await?;
    resolve_abandon(&client, &base, "abandon-completed").await?;

    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

pub async fn control_agent_create_admits_cleanup_repair_when_proof_is_missing() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("repair-reborn-http", None).await?;
    host.get_or_create_agent("repair-reborn-http").await?;
    host.spawn_daemon_deletion_coordinator();
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    client
        .delete(format!("{base}/api/control/agents/repair-reborn-http"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    let wait_for_completed_deletion = |stage: &'static str| {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/repair-reborn-http/delete-status");
        async move {
            let last_status = std::sync::Arc::new(std::sync::Mutex::new(serde_json::Value::Null));
            let last_for_poll = last_status.clone();
            let poll_res = wait_until_async_for(Duration::from_secs(15), || {
                let client = client.clone();
                let url = url.clone();
                let last_for_poll = last_for_poll.clone();
                async move {
                    let status: serde_json::Value = client.get(url).send().await?.json().await?;
                    *last_for_poll.lock().unwrap() = status.clone();
                    let job_status = &status["job"]["status"];
                    if job_status == "needs_attention" || job_status == "quarantined" {
                        anyhow::bail!(
                            "deletion stopped during {stage}: {}",
                            serde_json::to_string(&status).unwrap_or_default()
                        );
                    }
                    Ok(job_status == "completed")
                }
            })
            .await;
            if let Err(err) = poll_res {
                let snapshot = last_status.lock().unwrap().clone();
                return Err(err.context(format!(
                    "waiting for completed deletion at stage `{stage}`; last delete-status: {snapshot}"
                )));
            }
            Ok(())
        }
    };

    wait_for_completed_deletion("initial_delete").await?;

    // Simulate a legacy completed job whose proof was lost after the job
    // completed. Recreate must admit a cleanup repair instead of attempting
    // reincarnation against an unproven tombstone.
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "DELETE FROM runtime_metadata WHERE key = ?1",
            ["agent_deletion_cleanup:repair-reborn-http"],
        )?;
        Ok(())
    })?;

    let response = client
        .post(format!(
            "{base}/api/control/agents/repair-reborn-http/create"
        ))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = response.json().await?;
    assert_eq!(body["code"], "deletion_cleanup_repair_started");
    assert_eq!(body["context"]["agent_id"], "repair-reborn-http");
    assert_eq!(body["context"]["repair_admitted"], "true");
    assert!(body["hint"]
        .as_str()
        .is_some_and(|hint| hint.contains("retry creating the agent")));

    wait_for_completed_deletion("recreation_cleanup_repair").await?;

    let recreated: serde_json::Value = client
        .post(format!(
            "{base}/api/control/agents/repair-reborn-http/create"
        ))
        .json(&serde_json::json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(recreated["identity"]["status"], "active");
    assert_eq!(recreated["identity"]["incarnation"], 2);

    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

#[cfg(unix)]
pub async fn control_agent_delete_fails_closed_when_home_is_symlink() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("delete-symlink", None).await?;
    host.get_or_create_agent("delete-symlink").await?;

    // Tamper with the agent home: replace it with a symlink to a directory
    // outside the agents root. Deletion must fail the job, not the victim.
    let agents_root = host.config().data_dir.join("agents");
    let home = agents_root.join("delete-symlink");
    let victim = tempdir()?;
    std::fs::write(victim.path().join("sentinel.txt"), "keep me")?;
    std::fs::remove_dir_all(&home)?;
    std::os::unix::fs::symlink(victim.path(), &home)?;

    host.spawn_daemon_deletion_coordinator();
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();
    let response: serde_json::Value = client
        .delete(format!("{base}/api/control/agents/delete-symlink"))
        .json(&serde_json::json!({}))
        .send()
        .await?
        .json()
        .await?;
    let deletion_id = response["job"]["deletion_id"]
        .as_str()
        .expect("deletion id")
        .to_string();

    wait_until_async_for(Duration::from_secs(10), || {
        let client = client.clone();
        let url = format!("{base}/api/control/agents/delete-symlink/delete-status");
        async move {
            let status: serde_json::Value = client.get(url).send().await?.json().await?;
            Ok(status["job"]["status"] == serde_json::json!("retryable_failed"))
        }
    })
    .await?;

    let status: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/delete-symlink/delete-status"
        ))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(status["identity"]["status"], "deleting");
    assert_eq!(status["job"]["deletion_id"], deletion_id);
    assert!(
        status["job"]["last_error"]
            .as_str()
            .unwrap_or_default()
            .contains("is a symlink"),
        "deletion phase={}, last_error={}; sentinel_exists={}, home_metadata={:?}",
        status["job"]["phase"],
        status["job"]["last_error"],
        victim.path().join("sentinel.txt").exists(),
        home.symlink_metadata()
    );
    assert!(victim.path().join("sentinel.txt").exists());
    assert!(home.symlink_metadata().is_ok());

    host.shutdown_daemon_deletion_coordinator().await;
    server.abort();
    Ok(())
}

pub async fn control_agent_name_validation_and_default_rename_are_applied() -> Result<()> {
    let (_host, base, server) = spawn_server().await?;
    let client = Client::new();

    let invalid_create = client
        .post(format!("{base}/api/control/agents/invalid-name/create"))
        .json(&serde_json::json!({ "name": "   " }))
        .send()
        .await?;
    assert_eq!(invalid_create.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        invalid_create.json::<serde_json::Value>().await?["code"],
        "agent_name_invalid"
    );

    // The configured default agent is public and self-owned, so it can be
    // renamed like any other user agent; only its stable `agent_id` is kept.
    let default_rename = client
        .patch(format!("{base}/api/control/agents/default/name"))
        .json(&serde_json::json!({ "name": "Renamed Default" }))
        .send()
        .await?;
    assert_eq!(default_rename.status(), reqwest::StatusCode::OK);
    let default_renamed: serde_json::Value = default_rename.json().await?;
    assert_eq!(
        default_renamed["identity"]["agent_id"],
        serde_json::json!("default")
    );
    assert_eq!(
        default_renamed["identity"]["name"],
        serde_json::json!("Renamed Default")
    );

    // The agents list reports rename eligibility so UIs can gate the entry
    // point: the configured default agent is renameable, and so is a created
    // named agent.
    let created: serde_json::Value = client
        .post(format!("{base}/api/control/agents/renamable-http/create"))
        .json(&serde_json::json!({ "name": "Renamable One" }))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(created["identity"]["status"], "active");

    let list: serde_json::Value =
        get_ready_observer_response(&client, format!("{base}/api/agents/list"))
            .await?
            .json()
            .await?;
    let identities = list
        .as_array()
        .expect("agents list array")
        .iter()
        .map(|entry| &entry["identity"])
        .collect::<Vec<_>>();
    let default_identity = identities
        .iter()
        .find(|identity| identity["is_default_agent"] == serde_json::json!(true))
        .expect("default agent identity");
    assert_eq!(default_identity["can_rename"], serde_json::json!(true));
    let named_identity = identities
        .iter()
        .find(|identity| identity["agent_id"] == serde_json::json!("renamable-http"))
        .expect("named agent identity");
    assert_eq!(named_identity["can_rename"], serde_json::json!(true));

    server.abort();
    Ok(())
}

#[cfg(unix)]
pub async fn control_prompt_is_open_over_unix_socket_auto() -> Result<()> {
    let config = test_config();
    let (_host, socket_path, server) = spawn_unix_server(config).await?;
    let response = unix_request(
        &socket_path,
        "POST",
        "/api/control/agents/default/prompt",
        &[("content-type", "application/json")],
        Some(br#"{ "text": "hello" }"#),
    )
    .await?;
    assert_eq!(response.status, 200);
    server.abort();
    Ok(())
}

#[cfg(unix)]
pub async fn oidc_unix_socket_uses_trusted_local_admission_and_identity() -> Result<()> {
    let mut config = TestConfigBuilder::new().build_retained();
    config.auth.mode = holon::authentication::AuthenticationMode::Oidc;
    config.auth.oidc = Some(holon::authentication::OidcProviderConfig {
        issuer_url: "https://issuer.example.com".to_string(),
        client_id: "holon-test".to_string(),
        client_secret_env: None,
        redirect_uri: None,
    });
    let (host, socket_path, server) = spawn_unix_server(config).await?;
    let runtime = host.default_runtime().await?;

    let list = unix_request(
        &socket_path,
        "GET",
        "/api/agents/list",
        &[
            ("authorization", "Bearer stale-remote-credential"),
            ("cookie", "holon_session=stale-session"),
        ],
        None,
    )
    .await?;
    assert_eq!(list.status, 200);

    let prompt = unix_request(
        &socket_path,
        "POST",
        "/api/control/agents/default/prompt",
        &[
            ("authorization", "Bearer stale-remote-credential"),
            ("cookie", "holon_session=stale-session"),
            ("content-type", "application/json"),
        ],
        Some(br#"{ "text": "trusted unix oidc" }"#),
    )
    .await?;
    assert_eq!(prompt.status, 200);

    wait_until(|| {
        Ok(runtime
            .storage()
            .read_recent_messages(10)?
            .iter()
            .any(|message| {
                matches!(
                    &message.body,
                    MessageBody::Text { text } if text == "trusted unix oidc"
                ) && message.origin
                    == MessageOrigin::Operator {
                        actor_id: Some("control".into()),
                        actor_display_name: None,
                    }
            }))
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn agent_state_route_returns_aggregated_snapshot() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "snapshot bootstrap" }))
        .send()
        .await?;
    wait_until(|| Ok(runtime.storage().read_recent_events(1)?.first().is_some())).await?;

    let state_payload: serde_json::Value =
        get_ready_observer_response(&client, format!("{base}/api/agents/default/state"))
            .await?
            .json()
            .await?;

    assert!(state_payload["agent"].is_object());
    assert!(state_payload["agent"]["scheduling_posture"]["posture"].is_string());
    assert!(state_payload["agent"]["scheduling_posture"]["reason"].is_string());
    assert!(state_payload["session"].is_object());
    assert!(state_payload["tasks"].is_array());
    assert!(state_payload.get("transcript_tail").is_none());
    assert!(state_payload.get("operator_messages").is_none());
    assert!(state_payload.get("events_tail").is_none());
    assert!(state_payload.get("briefs_tail").is_none());
    assert!(state_payload.get("brief").is_none());
    assert!(state_payload["timers"].is_array());
    assert!(state_payload["work_items"].is_array());
    assert!(state_payload.get("work_plan").is_none());
    assert!(state_payload["external_triggers"].is_array());
    assert!(state_payload["workspace"].is_object());
    assert!(state_payload.get("operator_notifications").is_none());
    assert!(state_payload.get("execution").is_none());
    assert!(state_payload.get("cursor").is_none());
    let agent = state_payload["agent"]
        .as_object()
        .expect("state agent should be an object");
    for heavy_field in [
        "execution",
        "loaded_agents_md",
        "skills",
        "token_usage",
        "active_wait_conditions",
        "active_external_triggers",
        "recent_operator_notifications",
    ] {
        assert!(
            !agent.contains_key(heavy_field),
            "/state agent DTO must not expose {heavy_field}"
        );
    }
    let agent_runtime = agent["agent"]
        .as_object()
        .expect("state agent runtime should be an object");
    for domain_field in [
        "working_memory",
        "tool_latency",
        "active_skills",
        "last_continuation",
        "execution_profile",
    ] {
        assert!(
            !agent_runtime.contains_key(domain_field),
            "/state agent runtime DTO must not expose {domain_field}"
        );
    }

    server.abort();
    Ok(())
}

pub async fn runtime_search_route_returns_memory_search_results() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator:test".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "http memory search sentinel issue1879".into(),
        },
    );
    message.id = "msg-http-search-memory-v2".into();
    runtime.storage().append_message(&message)?;
    holon::memory::rebuild_memory_index(runtime.storage(), None)?;
    let mut pending_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator:test".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "http memory search pending issue1879".into(),
        },
    );
    pending_message.id = "msg-http-search-memory-pending-v2".into();
    runtime.storage().append_message(&pending_message)?;

    let response = client
        .post(format!("{base}/api/search"))
        .json(&serde_json::json!({
            "query": "issue1879",
            "limit": 5,
            "types": [" message ", "message"]
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["query"], "issue1879");
    assert_eq!(payload["limit"], 5);
    assert!(payload["index_status"].is_object());

    let http_refs = payload["results"]
        .as_array()
        .expect("search results should be an array")
        .iter()
        .map(|result| {
            result["source_ref"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect::<Vec<_>>();
    let tool_result = runtime.search_memory("issue1879", 5, false).await?;
    assert_eq!(
        payload["index_status"]["freshness"],
        serde_json::to_value(tool_result.index_status.freshness)?
    );
    let tool_refs = tool_result
        .results
        .into_iter()
        .map(|result| result.source_ref)
        .collect::<Vec<_>>();
    assert_eq!(http_refs, tool_refs);
    assert!(payload["results"].as_array().unwrap().iter().any(|result| {
        result["kind"] == "message"
            && result["source_ref"] == "message:msg-http-search-memory-v2"
            && result["scope_kind"] == "agent"
    }));

    server.abort();
    Ok(())
}

pub async fn runtime_search_route_filters_memory_results_by_agent_ids() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("alpha", None).await?;
    host.create_named_agent("beta", None).await?;
    let alpha = host.get_or_create_agent("alpha").await?;
    let beta = host.get_or_create_agent("beta").await?;

    let mut alpha_message = MessageEnvelope::new(
        "alpha",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator:test".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "shared agent search sentinel agentfilter1879 alpha".into(),
        },
    );
    alpha_message.id = "msg-http-search-alpha".into();
    alpha.storage().append_message(&alpha_message)?;
    holon::memory::rebuild_memory_index(alpha.storage(), None)?;

    let mut beta_message = MessageEnvelope::new(
        "beta",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator:test".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "shared agent search sentinel agentfilter1879 beta".into(),
        },
    );
    beta_message.id = "msg-http-search-beta".into();
    beta.storage().append_message(&beta_message)?;
    holon::memory::rebuild_memory_index(beta.storage(), None)?;

    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{base}/api/search"))
        .json(&serde_json::json!({
            "query": "agentfilter1879",
            "limit": 10,
            "agent_ids": ["alpha"]
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = response.json().await?;
    let results = payload["results"].as_array().expect("results array");
    assert!(results.iter().any(|result| {
        result["agent_id"] == "alpha" && result["source_ref"] == "message:msg-http-search-alpha"
    }));
    assert!(results.iter().all(|result| result["agent_id"] == "alpha"));

    let response = client
        .post(format!("{base}/api/search"))
        .json(&serde_json::json!({
            "query": "agentfilter1879",
            "limit": 10,
            "agent_ids": ["alpha", "beta"]
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = response.json().await?;
    let refs = payload["results"]
        .as_array()
        .expect("results array")
        .iter()
        .map(|result| result["source_ref"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert!(refs.contains(&"message:msg-http-search-alpha"));
    assert!(refs.contains(&"message:msg-http-search-beta"));

    let response = client
        .post(format!("{base}/api/search"))
        .json(&serde_json::json!({
            "query": "agentfilter1879",
            "limit": 10
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(response.json::<serde_json::Value>().await?["results"]
        .as_array()
        .expect("results array")
        .is_empty());

    server.abort();
    Ok(())
}

pub async fn agent_brief_route_returns_full_brief_by_id() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "brief detail route" }))
        .send()
        .await?;
    assert!(response.status().is_success());

    wait_until(|| {
        Ok(runtime
            .storage()
            .read_recent_briefs(10)?
            .iter()
            .any(|brief| !brief.text.trim().is_empty()))
    })
    .await?;
    let brief = runtime
        .storage()
        .read_recent_briefs(10)?
        .into_iter()
        .find(|brief| !brief.text.trim().is_empty())
        .expect("brief should be persisted");

    let detail = client
        .get(format!("{base}/api/agents/default/briefs/{}", brief.id))
        .send()
        .await?;
    assert_eq!(detail.status(), reqwest::StatusCode::OK);
    let returned: BriefRecord = detail.json().await?;

    assert_eq!(returned.id, brief.id);
    assert_eq!(returned.agent_id, "default");
    assert_eq!(returned.text, brief.text);

    server.abort();
    Ok(())
}

pub async fn agent_briefs_batch_get_returns_found_missing_and_scoped_briefs() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();
    let first = BriefRecord::new("default", BriefKind::Result, "first brief", None, None);
    let second = BriefRecord::new("default", BriefKind::Failure, "second brief", None, None);
    let other_agent = BriefRecord::new("other-agent", BriefKind::Result, "scoped out", None, None);
    runtime.storage().append_brief(&first)?;
    runtime.storage().append_brief(&second)?;
    runtime.storage().append_brief(&other_agent)?;

    let response = client
        .post(format!("{base}/api/agents/default/briefs:batchGet"))
        .json(&serde_json::json!({
            "brief_ids": [second.id, "missing-brief", other_agent.id, first.id, second.id, ""]
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = response.json().await?;
    let briefs = body["briefs"].as_array().expect("briefs array");
    assert_eq!(briefs.len(), 2);
    assert_eq!(briefs[0]["id"], second.id);
    assert_eq!(briefs[1]["id"], first.id);
    assert_eq!(
        body["missing_brief_ids"],
        serde_json::json!(["missing-brief", other_agent.id])
    );

    server.abort();
    Ok(())
}

fn cold_route_fixture_host() -> Result<RuntimeHost> {
    let config = test_config();
    let db = holon::runtime_db::RuntimeDb::open_and_migrate(
        config.runtime_db_path(),
        config.runtime_db_lock_path(),
    )?;
    let agent_id = config.default_agent_id.clone();
    let identity = holon::types::AgentIdentityRecord::new(
        &agent_id,
        holon::types::AgentKind::Default,
        holon::types::AgentVisibility::Public,
        holon::types::AgentOwnership::SelfOwned,
        holon::types::AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().upsert(&identity)?;
    let mut state = AgentState::new(&agent_id);
    state.status = AgentStatus::Asleep;
    let mut workspace = holon::types::WorkspaceEntry::new(
        "cold-workspace",
        config.home_dir.join("cold-project"),
        Some("cold-repository".into()),
    );
    workspace.workspace_alias = Some("cold-alias".into());
    db.workspace_entries().upsert(&workspace)?;
    state.attached_workspaces.push(workspace.workspace_id);
    db.agent_states()
        .initialize_cold_for_fixture(&state, identity.incarnation)?;
    drop(db);
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok")))
}

pub async fn unloaded_agent_state_route_uses_storage_without_starting_runtime() -> Result<()> {
    let host = cold_route_fixture_host()?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let agent_id = host.config().default_agent_id.clone();
    let agent_state_path = host
        .config()
        .data_dir
        .join("agents")
        .join(&agent_id)
        .join(".holon/state/agent.json");
    assert!(!host.has_runtime_entry_for_fixture(&agent_id).await);
    assert!(!agent_state_path.exists());

    let response = reqwest::Client::new()
        .get(format!("{base}/api/agents/{agent_id}/state"))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = response.json().await?;

    assert_eq!(payload["agent"]["agent"]["status"], "asleep");
    let workspaces = payload["workspace"]["workspaces"]
        .as_array()
        .expect("cold workspace metadata");
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0]["workspace_id"], "cold-workspace");
    assert_eq!(workspaces[0]["workspace_alias"], "cold-alias");
    assert_eq!(workspaces[0]["repo_name"], "cold-repository");
    assert_eq!(
        workspaces[0]["workspace_anchor"],
        host.config()
            .home_dir
            .join("cold-project")
            .display()
            .to_string()
    );
    assert!(!host.has_runtime_entry_for_fixture(&agent_id).await);
    assert!(
        !agent_state_path.exists(),
        "GET /state must not initialize agent storage or start a runtime"
    );

    server.abort();
    Ok(())
}

pub async fn unloaded_agent_detail_route_uses_storage_without_starting_runtime() -> Result<()> {
    let host = cold_route_fixture_host()?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let agent_id = host.config().default_agent_id.clone();
    let agent_state_path = host
        .config()
        .data_dir
        .join("agents")
        .join(&agent_id)
        .join(".holon/state/agent.json");
    assert!(!host.has_runtime_entry_for_fixture(&agent_id).await);
    assert!(!agent_state_path.exists());

    let response = reqwest::Client::new()
        .get(format!("{base}/api/agents/{agent_id}"))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = response.json().await?;

    assert_eq!(payload["agent"]["status"], "asleep");
    assert!(!host.has_runtime_entry_for_fixture(&agent_id).await);
    assert!(
        !agent_state_path.exists(),
        "GET /agents/{{agent_id}} must not initialize agent storage or start a runtime"
    );

    server.abort();
    Ok(())
}

pub async fn agent_state_route_scopes_work_items_to_requested_agent() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("alpha", None).await?;
    host.create_named_agent("beta", None).await?;
    let alpha = host.get_or_create_agent("alpha").await?;
    let beta = host.get_or_create_agent("beta").await?;
    let alpha_item = alpha
        .create_work_item("alpha scoped work item".into(), None, None, Vec::new())
        .await?;
    let beta_item = beta
        .create_work_item("beta scoped work item".into(), None, None, Vec::new())
        .await?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = reqwest::Client::new();

    let alpha_state: serde_json::Value =
        get_ready_observer_response(&client, format!("{base}/api/agents/alpha/state"))
            .await?
            .json()
            .await?;
    let beta_state: serde_json::Value =
        get_ready_observer_response(&client, format!("{base}/api/agents/beta/state"))
            .await?
            .json()
            .await?;

    let alpha_ids: Vec<String> = alpha_state["work_items"]
        .as_array()
        .expect("work_items array")
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_string))
        .collect();
    let beta_ids: Vec<String> = beta_state["work_items"]
        .as_array()
        .expect("work_items array")
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_string))
        .collect();

    assert!(
        alpha_ids.iter().any(|id| id == &alpha_item.id),
        "alpha state should include alpha work item: {alpha_ids:?}",
    );
    assert!(
        !alpha_ids.iter().any(|id| id == &beta_item.id),
        "alpha state must not leak beta work items: {alpha_ids:?}",
    );
    assert!(
        beta_ids.iter().any(|id| id == &beta_item.id),
        "beta state should include beta work item: {beta_ids:?}",
    );
    assert!(
        !beta_ids.iter().any(|id| id == &alpha_item.id),
        "beta state must not leak alpha work items: {beta_ids:?}",
    );

    server.abort();
    Ok(())
}

pub async fn agent_state_route_does_not_prune_stale_workspaces() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let stale_dir = tempdir()?;
    let workspace = host.ensure_workspace_entry(stale_dir.path().to_path_buf())?;
    let workspace_id = workspace.workspace_id.clone();
    runtime.attach_workspace(&workspace).await?;
    drop(stale_dir);
    let detached_before = runtime
        .storage()
        .read_recent_events(100)?
        .into_iter()
        .filter(|event| event.kind == "workspace_detached")
        .count();

    let response = get_ready_observer_response(
        &reqwest::Client::new(),
        format!("{base}/api/agents/default/state"),
    )
    .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let state = runtime.agent_state().await?;
    assert!(
        state.attached_workspaces.contains(&workspace_id),
        "GET /state must not mutate stale workspace attachments"
    );
    let detached_after = runtime
        .storage()
        .read_recent_events(100)?
        .into_iter()
        .filter(|event| event.kind == "workspace_detached")
        .count();
    assert_eq!(detached_after, detached_before);

    server.abort();
    Ok(())
}

pub async fn agent_state_route_includes_bootstrap_projection_fields_when_present() -> Result<()> {
    let mut config = test_config();
    let (host, base, server) = spawn_server_with_config(config.clone()).await?;
    let runtime = host.default_runtime().await?;
    // Create non-runnable through the runtime writer; create-then-pause can race the scheduler.
    let work_item = runtime
        .create_work_item(
            "bootstrap active work".into(),
            Some(holon::types::WorkItemPlanStatus::NeedsInput),
            None,
            vec![TodoItem {
                text: "expand /state".into(),
                state: TodoItemState::InProgress,
            }],
        )
        .await?;
    let work_item = runtime
        .update_work_item_fields(
            work_item.id,
            None,
            Some(holon::types::WorkItemPlanStatus::Draft),
            None,
            None,
            Some(Some("shape /state".into())),
        )
        .await?;
    runtime.pick_work_item(work_item.id.clone()).await?;
    assert_eq!(
        runtime.agent_state().await?.current_work_item_id.as_deref(),
        Some(work_item.id.as_str())
    );
    assert_eq!(work_item.blocked_by.as_deref(), Some("shape /state"));
    config.http_addr = base.trim_start_matches("http://").to_string();
    let local_client = LocalClient::new(config)?;
    let client = reqwest::Client::new();

    client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "bootstrap contract prompt" }))
        .send()
        .await?;
    wait_until(|| Ok(runtime.storage().read_recent_briefs(1)?.first().is_some())).await?;

    runtime
        .schedule_timer(5_000, None, Some("state timer".into()))
        .await?;
    runtime
        .create_callback(
            "wait for review".into(),
            "github".into(),
            "pr_reviewed".into(),
            Some("pull_request:249".into()),
            CallbackDeliveryMode::EnqueueMessage,
        )
        .await?;
    runtime.storage().append_brief(&BriefRecord::new(
        "default",
        BriefKind::Result,
        "newer brief",
        None,
        None,
    ))?;

    let runtime_work_items = runtime.latest_work_items().await?;
    assert!(
        runtime_work_items
            .iter()
            .any(|item| item.id == work_item.id && item.state != WorkItemState::Completed),
        "runtime work items missing expected bootstrap item: {:?}",
        runtime_work_items
    );

    let raw_snapshot: serde_json::Value =
        get_ready_observer_response(&client, format!("{base}/api/agents/default/state"))
            .await?
            .json()
            .await?;
    assert!(
        raw_snapshot["work_items"]
            .as_array()
            .map(|items| items.iter().any(|item| {
                item["id"] == serde_json::Value::String(work_item.id.clone())
                    && item["state"] != serde_json::Value::String("completed".into())
                    && item.get("todo_list").is_none()
                    && item.get("plan_artifact").is_none()
                    && item.get("work_refs").is_none()
            }))
            .unwrap_or(false),
        "raw snapshot missing expected work item: {}",
        raw_snapshot
    );
    assert!(raw_snapshot.get("operator_notifications").is_none());
    assert!(raw_snapshot.get("execution").is_none());
    assert!(
        raw_snapshot["agent"]
            .as_object()
            .is_some_and(|agent| !agent.contains_key("recent_operator_notifications")),
        "state agent should not embed recent operator notifications: {}",
        raw_snapshot["agent"]
    );

    let snapshot = local_client.agent_state_snapshot("default").await?;
    assert!(snapshot
        .timers
        .iter()
        .any(|timer| timer.content.instruction.as_deref() == Some("state timer")));
    assert!(snapshot
        .work_items
        .iter()
        .any(|item| item.id == work_item.id && item.state != WorkItemState::Completed));
    assert_eq!(
        snapshot
            .work_items
            .iter()
            .find(|item| item.id == work_item.id)
            .map(|item| item.id.clone()),
        Some(work_item.id.clone())
    );
    assert_eq!(snapshot.external_triggers.len(), 1);
    assert_eq!(
        snapshot.external_triggers[0].target_agent_id,
        snapshot.agent.identity.agent_id
    );
    assert!(
        raw_snapshot["external_triggers"][0]["external_trigger_id"].is_string(),
        "raw snapshot external trigger should expose external_trigger_id: {}",
        raw_snapshot["external_triggers"]
    );
    assert!(
        raw_snapshot["external_triggers"][0]["token_hash"].is_null(),
        "raw snapshot external trigger should not expose token_hash: {}",
        raw_snapshot["external_triggers"]
    );
    assert_eq!(
        snapshot
            .workspace
            .active_workspace()
            .map(|w| w.workspace_id.clone()),
        snapshot
            .agent
            .agent
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
    );
    assert!(snapshot.workspace.active_workspace().is_some());

    server.abort();
    Ok(())
}

pub async fn list_skills_includes_all_agent_skill_roots() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let agent_home = host.config().data_dir.join("agents/default");
    for (root, name) in [("skills", "alpha"), (".codex/skills", "beta")] {
        let skill_dir = agent_home.join(root).join(name);
        std::fs::create_dir_all(&skill_dir)?;
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: installed\n---\nbody"),
        )?;
    }

    let payload: serde_json::Value = Client::new()
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .json()
        .await?;
    let names = payload["skills"]
        .as_array()
        .expect("skills should be an array")
        .iter()
        .filter_map(|skill| skill["name"].as_str())
        .collect::<Vec<_>>();

    assert!(names.contains(&"alpha"));
    assert!(names.contains(&"beta"));

    server.abort();
    Ok(())
}

pub async fn agent_skills_endpoint_uses_effective_registry_snapshot() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let agent_home = host.config().data_dir.join("agents/default");
    let agent_skill_dir = agent_home.join("skills/shared-demo");
    std::fs::create_dir_all(&agent_skill_dir)?;
    std::fs::write(
        agent_skill_dir.join("SKILL.md"),
        "---\nname: shared-demo\ndescription: agent\n---\nbody",
    )?;

    let workspace_skill_dir = host.config().workspace_dir.join("skills/workspace-demo");
    std::fs::create_dir_all(&workspace_skill_dir)?;
    std::fs::write(
        workspace_skill_dir.join("SKILL.md"),
        "---\nname: workspace-demo\ndescription: workspace\n---\nbody",
    )?;

    let client = Client::new();
    let list_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .json()
        .await?;
    let listed_names = list_payload["skills"]
        .as_array()
        .expect("skills should be an array")
        .iter()
        .filter_map(|skill| skill["name"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(listed_names.contains("shared-demo"));
    assert!(!listed_names.contains("workspace-demo"));
    assert_eq!(
        list_payload["catalog_only_roots"],
        serde_json::json!([{"path":"skills/","reason":"distribution_library"}])
    );

    let curated = host
        .config()
        .workspace_dir
        .join(".agents/skills/workspace-demo/SKILL.md");
    std::fs::create_dir_all(curated.parent().unwrap())?;
    std::fs::write(&curated, "curated replacement")?;
    let curated_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        curated_payload["catalog_only_roots"],
        serde_json::json!([{"path":"skills/","reason":"distribution_library"}])
    );
    let same_name = curated_payload["skills"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|skill| skill["name"] == "workspace-demo")
        .collect::<Vec<_>>();
    assert_eq!(same_name.len(), 1);
    assert_eq!(same_name[0]["path"], curated.to_string_lossy().as_ref());
    std::fs::remove_file(curated)?;

    let list_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .json()
        .await?;
    let listed_names = list_payload["skills"]
        .as_array()
        .expect("skills should be an array")
        .iter()
        .filter_map(|skill| skill["name"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(!listed_names.contains("workspace-demo"));
    assert!(listed_names.contains("shared-demo"));

    std::fs::remove_dir_all(&agent_skill_dir)?;
    let list_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .json()
        .await?;
    assert!(!list_payload["skills"]
        .as_array()
        .expect("skills should be an array")
        .iter()
        .any(|skill| { skill["name"] == "workspace-demo" || skill["name"] == "shared-demo" }));
    assert_eq!(
        list_payload["catalog_only_roots"],
        serde_json::json!([{"path":"skills/","reason":"distribution_library"}])
    );

    server.abort();
    Ok(())
}

pub async fn agent_skills_endpoint_does_not_leak_stale_roots_between_agents() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("alpha", None).await?;

    let default_home = host.config().data_dir.join("agents/default");
    let default_skill_dir = default_home.join("skills/default-only");
    std::fs::create_dir_all(&default_skill_dir)?;
    std::fs::write(
        default_skill_dir.join("SKILL.md"),
        "---\nname: default-only\ndescription: default\n---\nbody",
    )?;

    let alpha_home = host.config().data_dir.join("agents/alpha");
    let alpha_skill_dir = alpha_home.join("skills/alpha-only");
    std::fs::create_dir_all(&alpha_skill_dir)?;
    std::fs::write(
        alpha_skill_dir.join("SKILL.md"),
        "---\nname: alpha-only\ndescription: alpha\n---\nbody",
    )?;

    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    let default_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .json()
        .await?;
    assert!(default_payload["skills"]
        .as_array()
        .expect("default skills should be an array")
        .iter()
        .any(|skill| skill["name"] == "default-only"));

    let alpha_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/alpha/skills"))
        .send()
        .await?
        .json()
        .await?;
    let alpha_skills = alpha_payload["skills"]
        .as_array()
        .expect("alpha skills should be an array");
    assert!(alpha_skills
        .iter()
        .any(|skill| skill["name"] == "alpha-only"));
    assert!(!alpha_skills
        .iter()
        .any(|skill| skill["name"] == "default-only"));

    server.abort();
    Ok(())
}

pub async fn agent_skill_detail_follows_active_execution_root_without_canonical_fallback(
) -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let workspace_root = host.config().workspace_dir.clone();
    let canonical_shared = workspace_root.join(".agents/skills/shared-detail");
    let canonical_only = workspace_root.join(".agents/skills/canonical-only");
    for (skill_dir, name, body) in [
        (&canonical_shared, "shared-detail", "canonical body"),
        (&canonical_only, "canonical-only", "canonical only body"),
    ] {
        std::fs::create_dir_all(skill_dir)?;
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: canonical\n---\n{body}"),
        )?;
    }

    let client = Client::new();
    let canonical_catalog: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .json()
        .await?;
    let canonical_skill_id = canonical_catalog["skills"]
        .as_array()
        .and_then(|skills| {
            skills
                .iter()
                .find(|skill| skill["name"] == "shared-detail")
                .and_then(|skill| skill["skill_id"].as_str())
        })
        .ok_or_else(|| anyhow::anyhow!("canonical workspace skill should be listed"))?;
    let canonical_detail: serde_json::Value = client
        .get(format!(
            "{base}/api/agents/default/skills/{canonical_skill_id}"
        ))
        .send()
        .await?
        .json()
        .await?;
    assert!(canonical_detail["content"]
        .as_str()
        .unwrap_or_default()
        .contains("canonical body"));

    let worktree_dir = tempdir()?;
    let worktree_root = worktree_dir.path().to_path_buf();
    let worktree_shared = worktree_root.join(".agents/skills/shared-detail");
    let worktree_only = worktree_root.join(".agents/skills/worktree-only");
    for (skill_dir, name, body) in [
        (&worktree_shared, "shared-detail", "worktree body"),
        (&worktree_only, "worktree-only", "worktree only body"),
    ] {
        std::fs::create_dir_all(skill_dir)?;
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: worktree\n---\n{body}"),
        )?;
    }
    runtime
        .enter_worktree(
            workspace_root,
            "main".into(),
            worktree_root,
            "skill-detail-test".into(),
        )
        .await?;

    let worktree_catalog: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .send()
        .await?
        .json()
        .await?;
    let worktree_skills = worktree_catalog["skills"]
        .as_array()
        .expect("worktree skills should be an array");
    assert_eq!(
        worktree_catalog["catalog_only_roots"],
        serde_json::json!([])
    );
    assert!(worktree_skills
        .iter()
        .any(|skill| skill["name"] == "worktree-only"));
    assert!(!worktree_skills
        .iter()
        .any(|skill| skill["name"] == "canonical-only"));
    let worktree_skill_id = worktree_skills
        .iter()
        .find(|skill| skill["name"] == "shared-detail")
        .and_then(|skill| skill["skill_id"].as_str())
        .ok_or_else(|| anyhow::anyhow!("worktree workspace skill should be listed"))?;
    assert_ne!(worktree_skill_id, canonical_skill_id);

    let worktree_detail: serde_json::Value = client
        .get(format!(
            "{base}/api/agents/default/skills/{worktree_skill_id}"
        ))
        .send()
        .await?
        .json()
        .await?;
    assert!(worktree_detail["content"]
        .as_str()
        .unwrap_or_default()
        .contains("worktree body"));

    let stale_canonical = client
        .get(format!(
            "{base}/api/agents/default/skills/{canonical_skill_id}"
        ))
        .send()
        .await?;
    assert_eq!(stale_canonical.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    Ok(())
}

pub async fn skills_catalog_returns_global_user_library_only() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let skill_name = format!("http-global-catalog-{}", std::process::id());
    let user_home = host
        .config()
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let user_skill_dir = user_home.join(".agents").join("skills").join(&skill_name);
    let _ = std::fs::remove_dir_all(&user_skill_dir);
    std::fs::create_dir_all(&user_skill_dir)?;
    std::fs::write(
        user_skill_dir.join("SKILL.md"),
        format!("---\nname: {skill_name}\ndescription: user\n---\nbody"),
    )?;

    let agent_home = host.config().data_dir.join("agents/default");
    let agent_skill_dir = agent_home.join("skills/agent-demo");
    std::fs::create_dir_all(&agent_skill_dir)?;
    std::fs::write(
        agent_skill_dir.join("SKILL.md"),
        "---\nname: shared-demo\ndescription: agent\n---\nbody",
    )?;

    let workspace_skill_dir = host
        .config()
        .workspace_dir
        .join(".agents/skills/workspace-demo");
    std::fs::create_dir_all(&workspace_skill_dir)?;
    std::fs::write(
        workspace_skill_dir.join("SKILL.md"),
        "---\nname: workspace-demo\ndescription: workspace\n---\nbody",
    )?;

    let client = Client::new();
    let payload: serde_json::Value = client
        .get(format!("{base}/api/skills/catalog"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(payload["library"], "user_global");
    let skills = payload["catalog"]
        .as_array()
        .expect("catalog should be an array");
    assert!(skills
        .iter()
        .any(|skill| skill["name"] == skill_name && skill["scope"] == "user_global"));
    assert!(!skills
        .iter()
        .any(|skill| skill["name"] == "shared-demo" || skill["name"] == "workspace-demo"));

    std::fs::remove_dir_all(&agent_skill_dir)?;
    let payload: serde_json::Value = client
        .get(format!("{base}/api/skills/catalog?scope=user_global"))
        .send()
        .await?
        .json()
        .await?;
    let skills = payload["catalog"]
        .as_array()
        .expect("catalog should be an array");
    assert!(skills.iter().any(|skill| skill["name"] == skill_name));

    let payload: serde_json::Value = client
        .get(format!("{base}/api/skills/catalog?scope=user"))
        .send()
        .await?
        .json()
        .await?;
    let skills = payload["catalog"]
        .as_array()
        .expect("catalog should be an array");
    assert!(skills.iter().any(|skill| skill["name"] == skill_name));

    let _ = std::fs::remove_dir_all(&user_skill_dir);
    server.abort();
    Ok(())
}

pub async fn skill_detail_returns_catalog_skill_markdown() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let skill_name = format!("http-skill-detail-{}", std::process::id());
    let user_home = host
        .config()
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let library_root = [".agents/skills", ".codex/skills", ".claude/skills"]
        .iter()
        .map(|suffix| user_home.join(suffix))
        .find(|path| path.is_dir())
        .unwrap_or_else(|| user_home.join(".agents").join("skills"));
    let user_skill_dir = library_root.join(&skill_name);
    std::fs::create_dir_all(&user_skill_dir)?;
    std::fs::write(
        user_skill_dir.join("SKILL.md"),
        format!("---\nname: {skill_name}\ndescription: detail\n---\n\nDetail body"),
    )?;

    let client = Client::new();
    let catalog: serde_json::Value = client
        .get(format!("{base}/api/skills/catalog"))
        .send()
        .await?
        .json()
        .await?;
    let skill_id = catalog["catalog"]
        .as_array()
        .and_then(|skills| {
            skills
                .iter()
                .find(|skill| skill["name"] == skill_name)
                .and_then(|skill| skill["skill_id"].as_str())
        })
        .ok_or_else(|| anyhow::anyhow!("test skill should appear in catalog"))?;

    let payload: serde_json::Value = client
        .get(format!("{base}/api/skills/catalog/{skill_id}"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(payload["library"], "user_global");
    assert_eq!(payload["skill"]["name"], skill_name);
    assert_eq!(payload["skill"]["scope"], "user_global");
    assert!(payload["content"]
        .as_str()
        .unwrap_or_default()
        .contains("Detail body"));

    let missing = client
        .get(format!("{base}/api/skills/catalog/not-a-real-skill"))
        .send()
        .await?;
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    let _ = std::fs::remove_dir_all(&user_skill_dir);
    server.abort();
    Ok(())
}

pub async fn install_skill_existing_destination_returns_conflict() -> Result<()> {
    let (_host, base, server) = spawn_server().await?;
    let client = Client::new();
    let skill_name = format!("http-install-conflict-{}", std::process::id());
    let local_skill_root = tempdir()?;
    let local_skill_path = local_skill_root.path().join(&skill_name);
    std::fs::create_dir_all(&local_skill_path)?;
    std::fs::write(
        local_skill_path.join("SKILL.md"),
        format!("---\nname: {skill_name}\ndescription: test skill\n---\n# Test skill\n"),
    )?;
    let payload = serde_json::json!({
        "kind": {
            "kind": "local",
            "path": local_skill_path
        }
    });

    let first = client
        .post(format!("{base}/api/control/agents/default/skills/install"))
        .json(&payload)
        .send()
        .await?;
    assert!(first.status().is_success());

    let second = client
        .post(format!("{base}/api/control/agents/default/skills/install"))
        .json(&payload)
        .send()
        .await?;
    assert_eq!(second.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = second.json().await?;
    assert_eq!(body["code"], "skill_already_installed");
    assert!(body["error"]
        .as_str()
        .unwrap_or_default()
        .contains("uninstall it first"));
    assert!(body["hint"]
        .as_str()
        .unwrap_or_default()
        .contains("uninstall"));

    server.abort();
    Ok(())
}

pub async fn add_skill_to_catalog_existing_destination_returns_conflict() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let client = Client::new();
    let skill_name = format!("http-catalog-conflict-{}", std::process::id());
    let local_skill_root = tempdir()?;
    let local_skill_path = local_skill_root.path().join(&skill_name);
    std::fs::create_dir_all(&local_skill_path)?;
    std::fs::write(
        local_skill_path.join("SKILL.md"),
        format!("# {skill_name}\n\nTemporary catalog conflict test skill.\n"),
    )?;
    let user_home = host
        .config()
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let library_root = [".agents/skills", ".codex/skills", ".claude/skills"]
        .iter()
        .map(|suffix| user_home.join(suffix))
        .find(|path| path.is_dir())
        .unwrap_or_else(|| user_home.join(".agents").join("skills"));
    let library_path = library_root.join(&skill_name);
    let _ = std::fs::remove_file(&library_path);
    let _ = std::fs::remove_dir_all(&library_path);
    let payload = serde_json::json!({
        "kind": {
            "kind": "local",
            "path": local_skill_path
        }
    });

    let first = client
        .post(format!("{base}/api/skills/catalog/add"))
        .json(&payload)
        .send()
        .await?;
    assert!(first.status().is_success());

    let second = client
        .post(format!("{base}/api/skills/catalog/add"))
        .json(&payload)
        .send()
        .await?;
    assert_eq!(second.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = second.json().await?;
    assert_eq!(body["code"], "skill_already_installed");

    let _ = std::fs::remove_file(&library_path);
    let _ = std::fs::remove_dir_all(&library_path);
    server.abort();
    Ok(())
}

pub async fn create_skill_install_job_installs_local_skill() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let client = Client::new();
    let skill_name = format!("http-job-skill-{}", std::process::id());
    let local_skill_root = tempdir()?;
    let local_skill_path = local_skill_root.path().join(&skill_name);
    std::fs::create_dir_all(&local_skill_path)?;
    std::fs::write(
        local_skill_path.join("SKILL.md"),
        format!("# {skill_name}\n\nTemporary job API test skill.\n"),
    )?;
    let user_home = host
        .config()
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let library_root = [".agents/skills", ".codex/skills", ".claude/skills"]
        .iter()
        .map(|suffix| user_home.join(suffix))
        .find(|path| path.is_dir())
        .unwrap_or_else(|| user_home.join(".agents").join("skills"));
    let library_path = library_root.join(&skill_name);
    let _ = std::fs::remove_file(&library_path);
    let _ = std::fs::remove_dir_all(&library_path);

    let response = client
        .post(format!("{base}/api/jobs"))
        .json(&serde_json::json!({
            "kind": "skill.install",
            "params": {
                "kind": {
                    "kind": "local",
                    "path": local_skill_path
                }
            }
        }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    let body: serde_json::Value = response.json().await?;
    let job_id = body["job"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("job id missing from response: {body}"))?
        .to_string();

    let mut terminal = None;
    for _ in 0..40 {
        let status = client
            .get(format!("{base}/api/jobs/{job_id}"))
            .send()
            .await?;
        assert!(status.status().is_success());
        let body: serde_json::Value = status.json().await?;
        let job = &body["job"];
        if matches!(job["status"].as_str(), Some("completed") | Some("failed")) {
            terminal = Some(job.clone());
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }

    let terminal = terminal.ok_or_else(|| anyhow::anyhow!("skill install job did not finish"))?;
    assert_eq!(terminal["kind"], "skill.install");
    assert_eq!(terminal["status"], "completed");
    assert_eq!(terminal["progress"]["current"], 1);
    assert_eq!(terminal["result"]["skill_name"], skill_name);
    assert!(library_path.join("SKILL.md").exists());

    let _ = std::fs::remove_file(&library_path);
    let _ = std::fs::remove_dir_all(&library_path);
    server.abort();
    Ok(())
}

pub async fn skill_library_add_remove_and_agent_enable_disable_are_separate() -> Result<()> {
    let config = test_config();
    let skill_name = format!("http-split-skill-{}", std::process::id());
    let local_skill_root = tempdir()?;
    let local_skill_path = local_skill_root.path().join(&skill_name);
    std::fs::create_dir_all(&local_skill_path)?;
    std::fs::write(
        local_skill_path.join("SKILL.md"),
        format!("# {skill_name}\n\nTemporary split API test skill.\n"),
    )?;
    let user_home = config
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let library_root = [".agents/skills", ".codex/skills", ".claude/skills"]
        .iter()
        .map(|suffix| user_home.join(suffix))
        .find(|path| path.is_dir())
        .unwrap_or_else(|| user_home.join(".agents").join("skills"));
    let library_path = library_root.join(&skill_name);
    let agent_skill_path = config
        .data_dir
        .join("agents")
        .join("default")
        .join("skills")
        .join(&skill_name);
    let _ = std::fs::remove_file(&library_path);
    let _ = std::fs::remove_dir_all(&library_path);
    let _ = std::fs::remove_file(&agent_skill_path);
    let _ = std::fs::remove_dir_all(&agent_skill_path);
    let bind_addr = config.http_addr.clone();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("route result")))?;
    attach_default_workspace(&host).await?;
    let router: Router = http::router(AppState::for_tcp(host));
    let listener = TcpListener::bind(&bind_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let base = format!("http://{addr}");
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });
    let client = Client::new();

    let add = client
        .post(format!("{base}/api/skills/catalog/add"))
        .json(&serde_json::json!({
            "kind": {
                "kind": "local",
                "path": local_skill_path
            }
        }))
        .send()
        .await?;
    let add_status = add.status();
    let add_body = add.text().await?;
    assert!(
        add_status.is_success(),
        "add failed: status={add_status}, body={add_body}"
    );
    assert!(library_path.join("SKILL.md").exists());
    assert!(!agent_skill_path.exists());

    let enable = client
        .post(format!("{base}/api/control/agents/default/skills/enable"))
        .json(&serde_json::json!({
            "name": skill_name
        }))
        .send()
        .await?;
    assert!(enable.status().is_success());
    assert!(agent_skill_path.exists());

    let disable = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .json(&serde_json::json!({
            "name": skill_name
        }))
        .send()
        .await?;
    assert!(disable.status().is_success());
    assert!(library_path.exists());
    assert!(!agent_skill_path.exists());

    let remove = client
        .post(format!("{base}/api/skills/catalog/remove"))
        .json(&serde_json::json!({
            "name": skill_name
        }))
        .send()
        .await?;
    assert!(remove.status().is_success());
    assert!(!library_path.exists());

    server.abort();
    Ok(())
}

pub async fn skill_library_reconcile_and_check_lock_file() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let client = Client::new();
    let skill_name = format!("http-lock-skill-{}", std::process::id());
    let user_home = host
        .config()
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let library_root = user_home.join(".agents").join("skills");
    let library_path = library_root.join(&skill_name);
    let lock_path = user_home.join(".agents").join(".skill-lock.json");
    let original_lock = std::fs::read(&lock_path).ok();
    let _ = std::fs::remove_file(&library_path);
    let _ = std::fs::remove_dir_all(&library_path);
    std::fs::create_dir_all(&library_path)?;
    std::fs::write(
        library_path.join("SKILL.md"),
        format!("# {skill_name}\n\nTemporary lock reconciliation test skill.\n"),
    )?;

    let check = client
        .post(format!("{base}/api/skills/catalog/check"))
        .json(&serde_json::json!({ "name": skill_name }))
        .send()
        .await?;
    assert!(check.status().is_success());
    let check_body: serde_json::Value = check.json().await?;
    assert!(check_body["result"]["warnings"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .any(|warning| warning
            .as_str()
            .unwrap_or_default()
            .contains("missing from .skill-lock.json")));

    let reconcile = client
        .post(format!("{base}/api/skills/catalog/reconcile"))
        .json(&serde_json::json!({ "name": skill_name }))
        .send()
        .await?;
    assert!(reconcile.status().is_success());
    let reconcile_body: serde_json::Value = reconcile.json().await?;
    assert_eq!(reconcile_body["result"]["added"][0], skill_name);
    assert!(reconcile_body["result"]["checked"]["warnings"]
        .as_array()
        .unwrap_or(&Vec::new())
        .is_empty());

    let lock: serde_json::Value = serde_json::from_slice(&std::fs::read(&lock_path)?)?;
    assert_eq!(lock["skills"][&skill_name]["name"], skill_name);
    assert_eq!(
        lock["skills"][&skill_name]["path"],
        library_path.to_string_lossy().to_string()
    );
    assert_eq!(lock["skills"][&skill_name]["source"], "local");

    let _ = std::fs::remove_file(&library_path);
    let _ = std::fs::remove_dir_all(&library_path);
    match original_lock {
        Some(contents) => std::fs::write(&lock_path, contents)?,
        None => {
            let _ = std::fs::remove_file(&lock_path);
        }
    }
    server.abort();
    Ok(())
}

async fn attach_workspace_for_agent(
    host: &RuntimeHost,
    agent_id: &str,
    workspace_dir: &std::path::Path,
) -> Result<()> {
    let runtime = host.get_operator_agent(agent_id).await?;
    let workspace = host.ensure_workspace_entry(workspace_dir.to_path_buf())?;
    runtime.attach_workspace(&workspace).await?;
    runtime
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::SharedRead,
            Some(workspace_dir.to_path_buf()),
            None,
        )
        .await?;
    Ok(())
}

pub async fn skills_disable_and_uninstall_workspace_and_user_source_contracts() -> Result<()> {
    let config = test_config();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("peer", None).await?;
    attach_workspace_for_agent(&host, "peer", &host.config().workspace_dir).await?;

    let workspace_dir = host.config().workspace_dir.clone();
    let ws_skill_path = workspace_dir.join(".agents/skills/repo-svc/SKILL.md");
    let ws_skill_contents = "---\nname: repo-svc\ndescription: Repo service skill\n---\nBody\n";
    std::fs::create_dir_all(ws_skill_path.parent().unwrap())?;
    std::fs::write(&ws_skill_path, ws_skill_contents)?;

    // Distribution-only skill under bare workspace `skills/` (not discovered).
    let dist_only_path = workspace_dir.join("skills/dist-only/SKILL.md");
    std::fs::create_dir_all(dist_only_path.parent().unwrap())?;
    std::fs::write(
        &dist_only_path,
        "---\nname: dist-only\ndescription: Distribution only\n---\nBody\n",
    )?;

    // User-global-only skill (visible to default agent, not to non-default peer).
    let user_home = host
        .config()
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let user_skill_path = user_home.join(".agents/skills/user-only/SKILL.md");
    std::fs::create_dir_all(user_skill_path.parent().unwrap())?;
    std::fs::write(
        &user_skill_path,
        "---\nname: user-only\ndescription: User global skill\n---\nBody\n",
    )?;

    // Peer agent has its own unrelated local skill that must stay untouched.
    let peer_home = host.config().data_dir.join("agents/peer");
    let peer_local_path = peer_home.join("skills/peer-local/SKILL.md");
    std::fs::create_dir_all(peer_local_path.parent().unwrap())?;
    std::fs::write(
        &peer_local_path,
        "---\nname: peer-local\ndescription: Peer local skill\n---\nBody\n",
    )?;

    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    // Confirm both agents see `repo-svc` as workspace-scoped before the operation.
    for agent_id in ["default", "peer"] {
        let list: serde_json::Value = client
            .get(format!("{base}/api/agents/{agent_id}/skills"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let repo_skill = list["skills"]
            .as_array()
            .expect("skills array")
            .iter()
            .find(|skill| skill["name"] == "repo-svc")
            .expect("repo-svc should be discoverable");
        assert_eq!(repo_skill["scope"], "workspace");
    }

    // Both `disable` and compatibility alias `uninstall` must return HTTP 409
    // with `skill_not_agent_installed` and actionable workspace guidance.
    for endpoint in ["disable", "uninstall"] {
        let response = client
            .post(format!(
                "{base}/api/control/agents/default/skills/{endpoint}"
            ))
            .json(&serde_json::json!({ "name": "repo-svc" }))
            .send()
            .await?;
        assert_eq!(
            response.status(),
            reqwest::StatusCode::CONFLICT,
            "{endpoint} on workspace-only skill should return 409"
        );
        let body: serde_json::Value = response.json().await?;
        assert_eq!(body["code"], "skill_not_agent_installed");
        assert_eq!(body["effective_scope"], "workspace");
        assert_eq!(body["changed"], false);
        let error_text = body["error"].as_str().unwrap_or_default();
        let hint_text = body["hint"].as_str().unwrap_or_default();
        assert!(error_text.contains("workspace"), "error: {error_text}");
        assert!(
            error_text.to_ascii_lowercase().contains("no changes"),
            "error should state no changes were made: {error_text}"
        );
        assert!(
            hint_text.contains("holon skills list"),
            "hint should mention holon skills list: {hint_text}"
        );
        assert!(
            hint_text.contains("AGENTS.md"),
            "hint should mention AGENTS.md: {hint_text}"
        );
        assert!(
            hint_text.to_ascii_lowercase().contains("does not revoke"),
            "hint should clarify AGENTS.md does not revoke service access: {hint_text}"
        );
    }

    // Re-read both agents' skill lists and confirm shared file & peer agent are untouched.
    for agent_id in ["default", "peer"] {
        let list: serde_json::Value = client
            .get(format!("{base}/api/agents/{agent_id}/skills"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let repo_skill = list["skills"]
            .as_array()
            .expect("skills array")
            .iter()
            .find(|skill| skill["name"] == "repo-svc")
            .expect("repo-svc must remain discoverable");
        assert_eq!(repo_skill["scope"], "workspace");
    }
    assert_eq!(std::fs::read_to_string(&ws_skill_path)?, ws_skill_contents);
    assert!(peer_local_path.is_file());

    // Confirm failed disable/uninstall did not append audit events on default agent.
    let audit_events = host
        .default_runtime()
        .await?
        .storage()
        .read_recent_events(200)?;
    assert!(
        !audit_events
            .iter()
            .any(|event| matches!(event.kind.as_str(), "skill_disabled" | "skill_uninstalled")),
        "failed disable/uninstall must not record audit events: {audit_events:?}"
    );

    // User-global-only skill: 409 on default agent (source=user_global), 404 on non-default peer.
    let user_default = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .json(&serde_json::json!({ "name": "user-only" }))
        .send()
        .await?;
    assert_eq!(user_default.status(), reqwest::StatusCode::CONFLICT);
    let user_body: serde_json::Value = user_default.json().await?;
    assert_eq!(user_body["code"], "skill_not_agent_installed");
    assert_eq!(user_body["effective_scope"], "user_global");
    assert!(
        !user_body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("workspace"),
        "user-global skill must not be mislabeled as workspace: {user_body}"
    );

    let user_peer = client
        .post(format!("{base}/api/control/agents/peer/skills/disable"))
        .json(&serde_json::json!({ "name": "user-only" }))
        .send()
        .await?;
    assert_eq!(user_peer.status(), reqwest::StatusCode::NOT_FOUND);
    let user_peer_body: serde_json::Value = user_peer.json().await?;
    assert_eq!(user_peer_body["code"], "skill_not_found");

    // Distribution-only bare `workspace/skills/dist-only` is NOT actually discovered -> 404.
    let dist_resp = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .json(&serde_json::json!({ "name": "dist-only" }))
        .send()
        .await?;
    assert_eq!(dist_resp.status(), reqwest::StatusCode::NOT_FOUND);
    let dist_body: serde_json::Value = dist_resp.json().await?;
    assert_eq!(dist_body["code"], "skill_not_found");

    // Unknown skill -> 404.
    let missing_resp = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .json(&serde_json::json!({ "name": "no-such-skill" }))
        .send()
        .await?;
    assert_eq!(missing_resp.status(), reqwest::StatusCode::NOT_FOUND);
    let missing_body: serde_json::Value = missing_resp.json().await?;
    assert_eq!(missing_body["code"], "skill_not_found");

    // Invalid names -> 400.
    for invalid in ["", ".", "..", "../escape", "a/b"] {
        let invalid_resp = client
            .post(format!("{base}/api/control/agents/default/skills/disable"))
            .json(&serde_json::json!({ "name": invalid }))
            .send()
            .await?;
        assert_eq!(
            invalid_resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "invalid name {invalid:?} should return 400"
        );
        let invalid_body: serde_json::Value = invalid_resp.json().await?;
        assert_eq!(invalid_body["code"], "invalid_skill_name");
    }

    server.abort();
    Ok(())
}

#[cfg(unix)]
fn create_test_symlink(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(src, dst)
}

#[cfg(windows)]
fn create_test_symlink(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(src, dst)
}

pub async fn skills_disable_shadowing_fallback_root_aliases_ambiguity_and_auth() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token("secret-token")
        .build_retained();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("peer", None).await?;
    attach_workspace_for_agent(&host, "peer", &host.config().workspace_dir).await?;

    let workspace_dir = host.config().workspace_dir.clone();
    let user_home = host
        .config()
        .user_home_dir
        .clone()
        .ok_or_else(|| anyhow::anyhow!("test user home must be configured"))?;
    let default_home = host.config().data_dir.join("agents/default");
    let peer_home = host.config().data_dir.join("agents/peer");

    // 1. Workspace shadows agent-local install of `shadowed`.
    let ws_shadowed = workspace_dir.join(".agents/skills/shadowed/SKILL.md");
    let agent_shadowed = default_home.join("skills/shadowed/SKILL.md");
    std::fs::create_dir_all(ws_shadowed.parent().unwrap())?;
    std::fs::create_dir_all(agent_shadowed.parent().unwrap())?;
    std::fs::write(&ws_shadowed, "---\nname: shadowed\n---\nworkspace copy")?;
    std::fs::write(&agent_shadowed, "---\nname: shadowed\n---\nagent copy")?;

    // 2. Agent-local install shadows user-global `fallback`.
    let user_fallback = user_home.join(".agents/skills/fallback/SKILL.md");
    let default_fallback = default_home.join("skills/fallback/SKILL.md");
    let peer_fallback = peer_home.join("skills/fallback/SKILL.md");
    std::fs::create_dir_all(user_fallback.parent().unwrap())?;
    std::fs::create_dir_all(default_fallback.parent().unwrap())?;
    std::fs::create_dir_all(peer_fallback.parent().unwrap())?;
    std::fs::write(&user_fallback, "---\nname: fallback\n---\nuser copy")?;
    std::fs::write(&default_fallback, "---\nname: fallback\n---\ndefault copy")?;
    std::fs::write(&peer_fallback, "---\nname: fallback\n---\npeer copy")?;

    // 3. AgentHome root alias (`.agents/skills -> ../skills`) with unique local skill `aliased`.
    let default_aliased = default_home.join("skills/aliased/SKILL.md");
    std::fs::create_dir_all(default_aliased.parent().unwrap())?;
    std::fs::write(&default_aliased, "---\nname: aliased\n---\nlocal copy")?;
    std::fs::create_dir_all(default_home.join(".agents"))?;
    create_test_symlink(
        std::path::Path::new("../skills"),
        &default_home.join(".agents/skills"),
    )?;

    // 4. Ambiguous duplicate install across distinct local roots on peer (`skills` + `.codex/skills`).
    for root in ["skills", ".codex/skills"] {
        let dup = peer_home.join(root).join("dup/SKILL.md");
        std::fs::create_dir_all(dup.parent().unwrap())?;
        std::fs::write(&dup, "---\nname: dup\n---\ndup copy")?;
    }

    // 5. Non-skill directory under peer `skills/not-a-skill`.
    let not_a_skill = peer_home.join("skills/not-a-skill");
    std::fs::create_dir_all(&not_a_skill)?;
    std::fs::write(not_a_skill.join("README.md"), "not a skill")?;

    // 6. Workspace single-skill symlink into bare `skills/` + unlinked bare skill.
    let bare_linked = workspace_dir.join("skills/bare-linked/SKILL.md");
    let bare_unlinked = workspace_dir.join("skills/bare-unlinked/SKILL.md");
    std::fs::create_dir_all(bare_linked.parent().unwrap())?;
    std::fs::create_dir_all(bare_unlinked.parent().unwrap())?;
    std::fs::write(&bare_linked, "---\nname: bare-linked\n---\nlinked")?;
    std::fs::write(&bare_unlinked, "---\nname: bare-unlinked\n---\nunlinked")?;
    create_test_symlink(
        std::path::Path::new("../../skills/bare-linked"),
        &workspace_dir.join(".agents/skills/bare-linked"),
    )?;

    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    // Auth guard is preserved on both disable and uninstall.
    for endpoint in ["disable", "uninstall"] {
        let unauth = client
            .post(format!(
                "{base}/api/control/agents/default/skills/{endpoint}"
            ))
            .json(&serde_json::json!({ "name": "aliased" }))
            .send()
            .await?;
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);
    }

    // Before disabling `shadowed`, winning scope is `workspace`, yet local install MUST still be removable.
    let pre_list: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .bearer_auth("secret-token")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let pre_shadowed = pre_list["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == "shadowed")
        .expect("shadowed present");
    assert_eq!(pre_shadowed["scope"], "workspace");

    let disable_shadowed = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "shadowed" }))
        .send()
        .await?;
    assert_eq!(disable_shadowed.status(), reqwest::StatusCode::OK);
    let shadowed_body: serde_json::Value = disable_shadowed.json().await?;
    assert_eq!(shadowed_body["still_effective"], true);
    assert_eq!(
        shadowed_body["remaining_effective_source"]["scope"],
        "workspace"
    );
    let shadowed_warning = shadowed_body["warning"].as_str().unwrap_or_default();
    assert!(
        shadowed_warning.contains("workspace")
            && shadowed_warning.contains("not completely disabled"),
        "warning should state remaining workspace source: {shadowed_warning}"
    );
    assert!(!agent_shadowed.exists());
    assert!(ws_shadowed.is_file());

    // Disabling `fallback` on default removes local copy and falls back to `user_global`.
    let disable_fallback = client
        .post(format!(
            "{base}/api/control/agents/default/skills/uninstall"
        ))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "fallback" }))
        .send()
        .await?;
    assert_eq!(disable_fallback.status(), reqwest::StatusCode::OK);
    let fallback_body: serde_json::Value = disable_fallback.json().await?;
    assert_eq!(fallback_body["compat"], "uninstall");
    assert_eq!(fallback_body["still_effective"], true);
    assert_eq!(
        fallback_body["remaining_effective_source"]["scope"],
        "user_global"
    );
    assert!(!default_fallback.exists());
    assert!(user_fallback.is_file());
    let post_default_list: serde_json::Value = client
        .get(format!("{base}/api/agents/default/skills"))
        .bearer_auth("secret-token")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let post_fallback = post_default_list["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == "fallback")
        .expect("fallback remains effective via user_global");
    assert_eq!(post_fallback["scope"], "user_global");

    // Disabling `fallback` on non-default peer removes local copy with NO remaining source.
    let peer_disable_fallback = client
        .post(format!("{base}/api/control/agents/peer/skills/disable"))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "fallback" }))
        .send()
        .await?;
    assert_eq!(peer_disable_fallback.status(), reqwest::StatusCode::OK);
    let peer_fallback_body: serde_json::Value = peer_disable_fallback.json().await?;
    assert_eq!(peer_fallback_body["still_effective"], false);
    assert!(peer_fallback_body.get("warning").is_none());
    assert!(!peer_fallback.exists());

    // AgentHome root alias (`skills` + `.agents/skills -> ../skills`) is treated as one root -> 200.
    let disable_aliased = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "aliased" }))
        .send()
        .await?;
    assert_eq!(disable_aliased.status(), reqwest::StatusCode::OK);
    let aliased_body: serde_json::Value = disable_aliased.json().await?;
    assert_eq!(aliased_body["still_effective"], false);
    assert!(!default_aliased.exists());

    // Ambiguous distinct local roots -> 409 `ambiguous_skill_installation`, neither removed.
    let dup_resp = client
        .post(format!("{base}/api/control/agents/peer/skills/disable"))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "dup" }))
        .send()
        .await?;
    assert_eq!(dup_resp.status(), reqwest::StatusCode::CONFLICT);
    let dup_body: serde_json::Value = dup_resp.json().await?;
    assert_eq!(dup_body["code"], "ambiguous_skill_installation");
    assert_eq!(dup_body["changed"], false);
    assert!(peer_home.join("skills/dup/SKILL.md").is_file());
    assert!(peer_home.join(".codex/skills/dup/SKILL.md").is_file());

    // Non-skill directory -> 409 `invalid_skill_installation`, untouched.
    let non_skill_resp = client
        .post(format!("{base}/api/control/agents/peer/skills/disable"))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "not-a-skill" }))
        .send()
        .await?;
    assert_eq!(non_skill_resp.status(), reqwest::StatusCode::CONFLICT);
    let non_skill_body: serde_json::Value = non_skill_resp.json().await?;
    assert_eq!(non_skill_body["code"], "invalid_skill_installation");
    assert!(not_a_skill.join("README.md").is_file());

    // Single-skill symlink from bare `skills/` into `.agents/skills/` -> 409 workspace;
    // unlinked sibling in bare `skills/` -> 404.
    let linked_resp = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "bare-linked" }))
        .send()
        .await?;
    assert_eq!(linked_resp.status(), reqwest::StatusCode::CONFLICT);
    let linked_body: serde_json::Value = linked_resp.json().await?;
    assert_eq!(linked_body["code"], "skill_not_agent_installed");
    assert_eq!(linked_body["effective_scope"], "workspace");

    let unlinked_resp = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .bearer_auth("secret-token")
        .json(&serde_json::json!({ "name": "bare-unlinked" }))
        .send()
        .await?;
    assert_eq!(unlinked_resp.status(), reqwest::StatusCode::NOT_FOUND);
    let unlinked_body: serde_json::Value = unlinked_resp.json().await?;
    assert_eq!(unlinked_body["code"], "skill_not_found");

    server.abort();
    Ok(())
}

#[cfg(unix)]
pub async fn skills_disable_propagates_permission_denied_as_500() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }

    struct ModeGuard(std::path::PathBuf, u32);
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1));
        }
    }

    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let default_home = host.config().data_dir.join("agents/default");
    let workspace_dir = host.config().workspace_dir.clone();
    let agent_skills_root = default_home.join("skills");
    let ws_skills_root = workspace_dir.join(".agents/skills");
    std::fs::create_dir_all(&agent_skills_root)?;
    std::fs::create_dir_all(ws_skills_root.join("demo"))?;
    std::fs::write(
        ws_skills_root.join("demo/SKILL.md"),
        "---\nname: demo\n---\nws",
    )?;

    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = Client::new();

    // Unreadable agent skills root -> HTTP 500 (never 404 or 409).
    std::fs::set_permissions(&agent_skills_root, std::fs::Permissions::from_mode(0o000))?;
    let _guard1 = ModeGuard(agent_skills_root.clone(), 0o755);
    let resp = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .json(&serde_json::json!({ "name": "demo" }))
        .send()
        .await?;
    assert_eq!(resp.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    drop(_guard1);

    // Unreadable workspace skills root -> HTTP 500 (never 404).
    std::fs::set_permissions(&ws_skills_root, std::fs::Permissions::from_mode(0o000))?;
    let _guard2 = ModeGuard(ws_skills_root.clone(), 0o755);
    let resp = client
        .post(format!("{base}/api/control/agents/default/skills/disable"))
        .json(&serde_json::json!({ "name": "demo" }))
        .send()
        .await?;
    assert_eq!(resp.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    drop(_guard2);

    server.abort();
    Ok(())
}

pub async fn control_agent_timezone_validates_and_requires_token() -> Result<()> {
    let mut config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    config.stored_config.runtime.timezone = Some("Asia/Tokyo".into());
    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let path = format!("{base}/api/control/agents/default/timezone");
    for (method, url) in [
        (reqwest::Method::GET, path.clone()),
        (reqwest::Method::POST, path.clone()),
        (reqwest::Method::POST, format!("{path}/clear")),
    ] {
        let response = client
            .request(method, url)
            .json(&serde_json::json!({"timezone": "UTC"}))
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    }
    let invalid = client
        .post(&path)
        .bearer_auth("secret")
        .json(&serde_json::json!({"timezone": "Not/AZone"}))
        .send()
        .await?;
    assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
    let initial: serde_json::Value = client
        .get(&path)
        .bearer_auth("secret")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(initial["effective_timezone"], "Asia/Tokyo");
    let set: serde_json::Value = client
        .post(&path)
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "timezone": "Asia/Shanghai",
            "authority_class": holon::types::AuthorityClass::OperatorInstruction,
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(set["effective_timezone"], "Asia/Shanghai");
    let clear: serde_json::Value = client
        .post(format!("{path}/clear"))
        .bearer_auth("secret")
        .json(&serde_json::json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(clear["effective_timezone"], "Asia/Tokyo");
    let runtime = host.get_operator_agent("default").await?;
    let events: Vec<_> = runtime
        .storage()
        .read_recent_events(100)?
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind.as_str(),
                "agent_timezone_set" | "agent_timezone_cleared"
            )
        })
        .collect();
    assert_eq!(events.len(), 2);
    for event in &events {
        assert_eq!(event.data["target_agent_id"], "default");
        assert_eq!(
            event.data["admission_context"],
            serde_json::json!(holon::types::AdmissionContext::ControlAuthenticated)
        );
    }
    let set_event = events
        .iter()
        .find(|event| event.kind == "agent_timezone_set")
        .expect("timezone set audit");
    assert_eq!(set_event.data["timezone_override"], "Asia/Shanghai");
    assert_eq!(set_event.data["effective_timezone"], "Asia/Shanghai");
    assert_eq!(
        set_event.data["provided_trust"],
        serde_json::json!(holon::types::AuthorityClass::OperatorInstruction)
    );
    let clear_event = events
        .iter()
        .find(|event| event.kind == "agent_timezone_cleared")
        .expect("timezone clear audit");
    assert!(clear_event.data["timezone_override"].is_null());
    assert_eq!(clear_event.data["effective_timezone"], "Asia/Tokyo");
    assert!(clear_event.data["provided_trust"].is_null());
    server.abort();
    Ok(())
}

pub async fn control_agent_model_override_set_and_clear_updates_status() -> Result<()> {
    let mut config = test_config();
    config.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6").unwrap();
    config
        .providers
        .get_mut(&holon::config::ProviderId::anthropic())
        .unwrap()
        .credential = Some("dummy".into());
    let (_host, base, server) = spawn_server_with_runtime_config(config).await?;
    let client = reqwest::Client::new();

    let set_response = client
        .post(format!("{base}/api/control/agents/default/model"))
        .json(&serde_json::json!({ "model": "anthropic/claude-haiku-4-5" }))
        .send()
        .await?;
    assert!(set_response.status().is_success());
    let set_payload: serde_json::Value = set_response.json().await?;
    assert_eq!(set_payload["model"]["source"], "agent_override");
    assert_eq!(
        set_payload["model"]["effective_model"],
        "anthropic@default/claude-haiku-4-5"
    );

    let status_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default/status?detail=full"))
        .send()
        .await?
        .json()
        .await?;
    let agent_payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default?detail=full"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(agent_payload, status_payload);
    assert_eq!(status_payload["model"]["source"], "agent_override");
    assert_eq!(
        status_payload["agent"]["model_override"],
        "anthropic@default/claude-haiku-4-5"
    );

    let clear_response = client
        .post(format!("{base}/api/control/agents/default/model/clear"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert!(clear_response.status().is_success());
    let clear_payload: serde_json::Value = clear_response.json().await?;
    assert_eq!(clear_payload["model"]["source"], "runtime_default");
    assert!(clear_payload["model"]["override_model"].is_null());

    server.abort();
    Ok(())
}

pub async fn control_agent_model_override_validates_codex_reasoning_effort() -> Result<()> {
    let mut config = test_config();
    config.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6").unwrap();
    config
        .providers
        .get_mut(&holon::config::ProviderId::anthropic())
        .unwrap()
        .credential = Some("dummy".into());
    config
        .providers
        .get_mut(&holon::config::ProviderId::openai_codex())
        .unwrap()
        .credential = Some(
        r#"{"tokens":{"access_token":"test-token","refresh_token":"test-refresh","account_id":"test-account"}}"#
            .into(),
    );
    let (_host, base, server) = spawn_server_with_runtime_config(config).await?;
    let client = reqwest::Client::new();

    let supported = client
        .post(format!("{base}/api/control/agents/default/model"))
        .json(&serde_json::json!({
            "model": "openai-codex/gpt-5.6-luna",
            "reasoning_effort": "max"
        }))
        .send()
        .await?;
    assert!(supported.status().is_success());

    let unsupported = client
        .post(format!("{base}/api/control/agents/default/model"))
        .json(&serde_json::json!({
            "model": "openai-codex/gpt-6-sol",
            "reasoning_effort": "none"
        }))
        .send()
        .await?;
    assert_eq!(unsupported.status(), reqwest::StatusCode::BAD_REQUEST);
    let unsupported_body = unsupported.text().await?;
    assert!(unsupported_body.contains("openai-codex/gpt-6-sol"));
    assert!(unsupported_body.contains("low, medium, high, xhigh"));

    let ultra = client
        .post(format!("{base}/api/control/agents/default/model"))
        .json(&serde_json::json!({
            "model": "openai-codex/gpt-5.6-luna",
            "reasoning_effort": "ultra"
        }))
        .send()
        .await?;
    assert_eq!(ultra.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(ultra.text().await?.contains("orchestration semantics"));

    let invalid_non_codex = client
        .post(format!("{base}/api/control/agents/default/model"))
        .json(&serde_json::json!({
            "model": "anthropic/claude-haiku-4-5",
            "reasoning_effort": "arbitrary"
        }))
        .send()
        .await?;
    assert_eq!(invalid_non_codex.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(invalid_non_codex
        .text()
        .await?
        .contains("must be one of none, low, medium, high, xhigh, max"));

    server.abort();
    Ok(())
}

pub async fn control_agent_model_service_tier_is_route_scoped() -> Result<()> {
    let mut config = test_config();
    config.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6").unwrap();
    config
        .providers
        .get_mut(&holon::config::ProviderId::anthropic())
        .unwrap()
        .credential = Some("dummy".into());
    config
        .providers
        .get_mut(&holon::config::ProviderId::openai_codex())
        .unwrap()
        .credential = Some(
        r#"{"tokens":{"access_token":"test-token","refresh_token":"test-refresh","account_id":"test-account"}}"#
            .into(),
    );
    let (_host, base, server) = spawn_server_with_runtime_config(config).await?;
    let client = reqwest::Client::new();

    let route = "openai-codex@default/gpt-6-astra";
    let url = format!("{base}/api/control/agents/default/model");
    for (input, expected) in [
        ("fast", "fast"),
        ("default", "default"),
        ("priority", "fast"),
    ] {
        let response = client
            .post(&url)
            .json(&serde_json::json!({
                "model": route, "reasoning_effort": "high", "service_tier": input,
            }))
            .send()
            .await?;
        assert!(response.status().is_success());
        let body: serde_json::Value = response.json().await?;
        assert_eq!(body["model"]["override_service_tier"], expected);
        assert_eq!(body["model"]["effective_service_tier"], expected);
        assert_eq!(body["model"]["override_reasoning_effort"], "high");
        let fresh: serde_json::Value = client
            .get(format!("{base}/api/agents/default/state"))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(fresh["agent"]["model"]["override_service_tier"], expected);
    }
    let rejected = client
        .post(&url)
        .json(&serde_json::json!({
            "model": "anthropic@default/claude-sonnet-4-6", "service_tier": "fast",
        }))
        .send()
        .await?;
    assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(rejected
        .text()
        .await?
        .contains("does not support service_tier"));
    let state: serde_json::Value = client
        .get(format!("{base}/api/agents/default/state"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(state["agent"]["model"]["override_service_tier"], "fast");
    let switched: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "model": "anthropic@default/claude-sonnet-4-6",
        }))
        .send()
        .await?
        .json()
        .await?;
    assert!(switched["model"]["override_service_tier"].is_null());
    assert!(switched["model"]["effective_service_tier"].is_null());
    let fresh: serde_json::Value = client
        .get(format!("{base}/api/agents/default/state"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        fresh["agent"]["model"]["effective_model"],
        "anthropic@default/claude-sonnet-4-6"
    );
    assert!(fresh["agent"]["model"]["override_service_tier"].is_null());
    server.abort();
    Ok(())
}

pub async fn control_prompt_requires_bearer_token_when_required() -> Result<()> {
    let config = test_config_with_paths(
        tempdir().unwrap().keep(),
        tempdir().unwrap().keep(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let denied = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
    let allowed = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .bearer_auth("secret")
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert!(allowed.status().is_success());
    server.abort();
    Ok(())
}

#[cfg(unix)]
pub async fn control_runtime_status_is_open_over_unix_socket_when_auth_required() -> Result<()> {
    let config = test_config_with_paths(
        tempdir().unwrap().keep(),
        tempdir().unwrap().keep(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    if let Some(parent) = config.socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_unix_with_runtime_service(
        host.clone(),
        Some(runtime_service),
    ));
    let listener = UnixListener::bind(&config.socket_path)?;
    let socket_path = config.socket_path.clone();
    let server = tokio::spawn(async move {
        let (_tx, rx) = tokio::sync::watch::channel(false);
        http::serve_unix(listener, router, rx).await?;
        Ok::<_, anyhow::Error>(())
    });

    let client = Client::builder().unix_socket(socket_path).build()?;
    let response = get_ready_observer_response(
        &client,
        "http://localhost/api/control/runtime/status".into(),
    )
    .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    server.abort();
    Ok(())
}

#[cfg(unix)]
pub async fn control_runtime_readiness_is_open_over_unix_socket_when_auth_required() -> Result<()> {
    let config = test_config_with_paths(
        tempdir().unwrap().keep(),
        tempdir().unwrap().keep(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    if let Some(parent) = config.socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_unix_with_runtime_service(
        host.clone(),
        Some(runtime_service),
    ));
    let listener = UnixListener::bind(&config.socket_path)?;
    let socket_path = config.socket_path.clone();
    let server = tokio::spawn(async move {
        let (_tx, rx) = tokio::sync::watch::channel(false);
        http::serve_unix(listener, router, rx).await?;
        Ok::<_, anyhow::Error>(())
    });

    let response = unix_request(
        &socket_path,
        "GET",
        "/api/control/runtime/readiness",
        &[],
        None,
    )
    .await?;
    assert_eq!(response.status, 200);

    server.abort();
    Ok(())
}

pub async fn control_prompt_rejects_oversized_body() -> Result<()> {
    use tower::ServiceExt;

    let mut config = test_config();
    config.stored_config.api.prompt.attachment_max_bytes = Some(1024 * 1024);
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok")))?;
    let router = http::router(AppState::for_tcp(host));
    let oversized_text = "x".repeat(33 * 1024 * 1024);
    // Exercise the real router without a TCP upload racing the early 413.
    let response = router
        .oneshot(
            axum::http::Request::post("/api/control/agents/default/prompt")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(serde_json::to_vec(
                    &serde_json::json!({ "text": oversized_text }),
                )?))?,
        )
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    let bytes = axum::body::to_bytes(response.into_body(), 32 * 1024).await?;
    let body: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(body["ok"], false);
    assert_eq!(body["code"], "request_body_too_large");
    assert_eq!(body["retryable"], false);
    Ok(())
}

pub async fn remote_tcp_surfaces_require_bearer_token_when_required() -> Result<()> {
    let config = test_config_with_paths(
        tempdir().unwrap().keep(),
        tempdir().unwrap().keep(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let base = format!("http://{addr}");
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });
    let client = reqwest::Client::new();

    for path in [
        "/api/handshake",
        "/api",
        "/api/control/runtime/status",
        "/api/control/runtime/config",
        "/api/agents/list",
        "/api/agents/default",
        "/api/agents/default/status",
        "/api/agents/default/state",
        "/api/agents/default/briefs",
        "/api/agents/default/briefs/brief-test",
        "/api/agents/default/transcript",
        "/api/agents/default/tasks",
        "/api/agents/default/timers",
        "/api/agents/default/worktree-summary",
        "/api/agents/default/skills",
        "/api/agents/default/events",
        "/api/agents/default/events/stream",
    ] {
        let denied = client.get(format!("{base}{path}")).send().await?;
        assert_eq!(
            denied.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "{path} should require bearer auth"
        );
        let body: serde_json::Value = denied.json().await?;
        assert_eq!(body["ok"], false, "{path} error should use envelope");
        assert!(
            body["error"].is_string(),
            "{path} error should include message: {body}"
        );
    }

    let handshake: serde_json::Value = client
        .get(format!("{base}/api/handshake"))
        .bearer_auth("secret")
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(handshake["protocol"]["version"], 1);
    assert_eq!(handshake["auth"]["mode"], "bearer");
    assert_eq!(handshake["runtime"]["default_agent"], "default");

    let agents = ready_observer_get(
        client
            .get(format!("{base}/api/agents/list"))
            .bearer_auth("secret"),
    )
    .await?;
    assert!(agents.status().is_success());

    let removed_agents = client
        .get(format!("{base}/api/agents"))
        .bearer_auth("secret")
        .send()
        .await?;
    assert_eq!(removed_agents.status(), reqwest::StatusCode::NOT_FOUND);
    let removed_body: serde_json::Value = removed_agents.json().await?;
    assert_eq!(removed_body["ok"], false);
    assert_eq!(removed_body["error"], "Not Found");

    let invalid_runtime_status = client
        .get(format!("{base}/api/control/runtime/status"))
        .bearer_auth("wrong")
        .send()
        .await?;
    assert_eq!(
        invalid_runtime_status.status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    let invalid_body: serde_json::Value = invalid_runtime_status.json().await?;
    assert_eq!(invalid_body["ok"], false);
    assert!(invalid_body["error"]
        .as_str()
        .unwrap_or_default()
        .contains("invalid control token"));

    let runtime_status = ready_observer_get(
        client
            .get(format!("{base}/api/control/runtime/status"))
            .bearer_auth("secret"),
    )
    .await?;
    assert!(runtime_status.status().is_success());

    let denied_enqueue = client
        .post(format!("{base}/api/enqueue"))
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert_eq!(denied_enqueue.status(), reqwest::StatusCode::UNAUTHORIZED);
    let denied_enqueue_body: serde_json::Value = denied_enqueue.json().await?;
    assert_eq!(denied_enqueue_body["ok"], false);
    assert!(denied_enqueue_body["error"].is_string());
    let allowed_enqueue = client
        .post(format!("{base}/api/enqueue"))
        .bearer_auth("secret")
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert!(allowed_enqueue.status().is_success());

    server.abort();
    Ok(())
}

pub async fn control_wake_records_contentful_system_tick_on_loopback_auto() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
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

    let allowed = client
        .post(format!("{base}/api/control/agents/default/wake"))
        .json(&serde_json::json!({
            "reason": "pr changed",
            "source": "github",
            "correlation_id": "corr-123"
        }))
        .send()
        .await?;
    assert!(allowed.status().is_success());
    let payload: serde_json::Value = allowed.json().await?;
    assert_eq!(payload["disposition"], "triggered");

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        let agent = runtime.storage().read_agent()?.expect("agent should exist");
        Ok(messages
            .iter()
            .any(|message| message.kind == holon::types::MessageKind::SystemTick)
            && agent
                .last_continuation
                .as_ref()
                .is_some_and(|continuation| {
                    continuation.class == ContinuationClass::LocalContinuation
                        && continuation.model_reentry
                }))
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn control_prompt_requires_bearer_token_for_non_loopback_auto() -> Result<()> {
    let mut config = test_config_with_paths(
        tempdir().unwrap().keep(),
        tempdir().unwrap().keep(),
        "0.0.0.0:0".into(),
        ControlAuthMode::Auto,
    );
    config.control_token = Some("secret".into());
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let denied = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);

    let allowed = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .bearer_auth("secret")
        .json(&serde_json::json!({ "text": "hello" }))
        .send()
        .await?;
    assert!(allowed.status().is_success());
    server.abort();
    Ok(())
}

#[cfg(unix)]
pub async fn control_prompt_records_message_admission_fields() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({
            "text": "hello",
            "work_item_id": "work-control-bound",
        }))
        .send()
        .await?;
    assert!(response.status().is_success());
    let accepted: serde_json::Value = response.json().await?;
    let message_id = accepted["message_id"]
        .as_str()
        .expect("control prompt should return message_id")
        .to_string();

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        let events = runtime.storage().read_recent_events(200)?;
        Ok(messages.iter().any(|message| {
            message.kind == MessageKind::OperatorPrompt
                && message.id == message_id
                && message.body
                    == MessageBody::Text {
                        text: "hello".into(),
                    }
                && message.delivery_surface == Some(MessageDeliverySurface::HttpControlPrompt)
                && message.admission_context == Some(AdmissionContext::LocalProcess)
                && message.authority_class == AuthorityClass::OperatorInstruction
                && message.priority == Priority::Interject
                && message.work_item_id.as_deref() == Some("work-control-bound")
        }) && events.iter().any(|event| {
            event.kind == "message_admitted"
                && event.data["delivery_surface"] == "http_control_prompt"
                && event.data["admission_context"] == "local_process"
                && event.data["authority_class"] == "operator_instruction"
        }))
    })
    .await?;

    let state_response = client
        .get(format!("{base}/api/agents/default/state"))
        .send()
        .await?;
    assert!(state_response.status().is_success());
    let state_payload: serde_json::Value = state_response.json().await?;
    assert!(state_payload.get("operator_messages").is_none());

    server.abort();
    Ok(())
}

pub async fn control_prompt_is_idempotent_for_native_clients() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let inbox = host
        .config()
        .agent_root_dir()
        .join("default")
        .join("media")
        .join("inbox");
    let client = reqwest::Client::new();
    let request = serde_json::json!({
        "text": "continue safely",
        "client_request_id": "android-request-1",
        "attachments": [{
            "kind": "file",
            "name": "notes.txt",
            "media_type": "text/plain",
            "data_base64": "Zmlyc3Q="
        }],
    });

    let first = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&request)
        .send()
        .await?;
    assert!(first.status().is_success());
    let first: serde_json::Value = first.json().await?;
    assert_eq!(first["disposition"], "accepted");
    assert_eq!(std::fs::read_dir(&inbox)?.count(), 1);

    let replay = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&request)
        .send()
        .await?;
    assert!(replay.status().is_success());
    let replay: serde_json::Value = replay.json().await?;
    assert_eq!(replay["disposition"], "duplicate");
    assert_eq!(replay["message_id"], first["message_id"]);
    assert_eq!(std::fs::read_dir(&inbox)?.count(), 1);

    let conflict = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({
            "text": "different content",
            "client_request_id": "android-request-1",
            "attachments": [{
                "kind": "file",
                "name": "notes.txt",
                "media_type": "text/plain",
                "data_base64": "ZGlmZmVyZW50"
            }],
        }))
        .send()
        .await?;
    assert_eq!(conflict.status(), reqwest::StatusCode::CONFLICT);
    let conflict: serde_json::Value = conflict.json().await?;
    assert_eq!(conflict["code"], "idempotency_conflict");
    assert_eq!(std::fs::read_dir(&inbox)?.count(), 1);

    server.abort();
    Ok(())
}

pub async fn control_prompt_attachment_limits_apply_after_config_reload() -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    let (host, base, server) = spawn_server().await?;
    // Reload must resolve a model even without ambient credentials. Replays
    // below never invoke this local provider.
    std::fs::write(
        &host.config().config_file_path,
        serde_json::to_vec(&serde_json::json!({
            "model": { "default": "ollama/qwen3:latest" }
        }))?,
    )?;
    let client = Client::new();
    let addr: SocketAddr = base.strip_prefix("http://").unwrap().parse()?;
    let handshake = client
        .get(format!("{base}/api/handshake"))
        .send()
        .await?
        .json::<serde_json::Value>()
        .await?;
    assert_eq!(
        handshake["limits"]["prompt_body_max_bytes"],
        128 * 1024 * 1024
    );
    assert_eq!(
        handshake["limits"]["prompt_image_attachment_max_bytes"],
        64 * 1024 * 1024
    );
    assert_eq!(
        handshake["limits"]["prompt_file_attachment_max_bytes"],
        64 * 1024 * 1024
    );

    // Exceeds both the old decoded attachment and encoded HTTP body limits.
    let data = STANDARD.encode(vec![b'x'; 25 * 1024 * 1024]);
    let response = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({
            "text": "large file",
            "client_request_id": "large-attachment",
            "attachments": [{
                "kind": "file",
                "name": "large.bin",
                "media_type": "application/octet-stream",
                "data_base64": data
            }]
        }))
        .send()
        .await?;
    assert!(response.status().is_success(), "{}", response.text().await?);

    // Reload rebuilds the runtime provider. Seed idempotent requests while the
    // stub is active so post-reload validation never calls an external model.
    for kind in ["image", "file"] {
        let response = client
            .post(format!("{base}/api/control/agents/default/prompt"))
            .json(&serde_json::json!({
                "text": "configured limit",
                "client_request_id": format!("attachment-limit-{kind}"),
                "attachments": [{
                    "kind": kind,
                    "media_type": if kind == "image" { "image/png" } else { "text/plain" },
                    "data_base64": "YWJj"
                }]
            }))
            .send()
            .await?;
        assert!(response.status().is_success(), "{}", response.text().await?);
    }
    let runtime = host.default_runtime().await?;
    wait_until(|| {
        let state = runtime.storage().read_agent()?.expect("agent should exist");
        Ok(state.pending == 0 && state.status == AgentStatus::Asleep)
    })
    .await?;

    for (update, expected_limit) in [
        (serde_json::json!({"value": 3}), 3),
        (serde_json::json!({"value": 134217728}), 128 * 1024 * 1024),
        (serde_json::json!({"unset": true}), 64 * 1024 * 1024),
    ] {
        let mut update = update;
        update["key"] = "api.prompt.attachment_max_bytes".into();
        let response = client
            .patch(format!("{base}/api/control/runtime/config"))
            .bearer_auth("secret")
            .json(&serde_json::json!({"updates": [update]}))
            .send()
            .await?;
        assert!(response.status().is_success());
        let payload: serde_json::Value = response.json().await?;
        assert_eq!(payload["results"][0]["effect"], "accepted_reload_scheduled");
        wait_for_runtime_config_reload(&client, addr, &payload).await?;
        assert_eq!(
            host.config()
                .stored_config
                .api
                .prompt
                .attachment_max_bytes(),
            expected_limit
        );
        let handshake: serde_json::Value = client
            .get(format!("{base}/api/handshake"))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(
            handshake["limits"]["prompt_body_max_bytes"],
            (expected_limit * 2).max(32 * 1024 * 1024)
        );
        assert_eq!(
            handshake["limits"]["prompt_image_attachment_max_bytes"],
            expected_limit
        );
        assert_eq!(
            handshake["limits"]["prompt_file_attachment_max_bytes"],
            expected_limit
        );

        if expected_limit == 3 {
            for kind in ["image", "file"] {
                for (data, expected_status) in [
                    ("YWJj", reqwest::StatusCode::OK),
                    ("YWJjZA==", reqwest::StatusCode::BAD_REQUEST),
                ] {
                    let response = client
                        .post(format!("{base}/api/control/agents/default/prompt"))
                        .json(&serde_json::json!({
                            "text": "configured limit",
                            "client_request_id": format!("attachment-limit-{kind}"),
                            "attachments": [{
                                "kind": kind,
                                "media_type": if kind == "image" { "image/png" } else { "text/plain" },
                                "data_base64": data
                            }]
                        }))
                        .send()
                        .await?;
                    assert_eq!(
                        response.status(),
                        expected_status,
                        "{kind}: {}",
                        response.text().await?
                    );
                }
            }
        }
        // The same >32 MiB body is rejected after lowering and accepted again
        // after raising/unsetting the limit; accepted replays stay model-free.
        let response = client
            .post(format!("{base}/api/control/agents/default/prompt"))
            .json(&serde_json::json!({
                "text": "large file",
                "client_request_id": "large-attachment",
                "attachments": [{
                    "kind": "file",
                    "name": "large.bin",
                    "media_type": "application/octet-stream",
                    "data_base64": data
                }]
            }))
            .send()
            .await?;
        assert_eq!(
            response.status(),
            if expected_limit == 3 {
                reqwest::StatusCode::PAYLOAD_TOO_LARGE
            } else {
                reqwest::StatusCode::OK
            }
        );
        if expected_limit != 3 {
            let payload: serde_json::Value = response.json().await?;
            assert_eq!(payload["disposition"], "duplicate");
        }
    }

    server.abort();
    Ok(())
}

pub async fn control_prompt_rejects_stopped_agent_without_queueing() -> Result<()> {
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
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "hello after stop" }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["code"], "agent_stopped");

    let stored = runtime.storage().read_recent_messages(10)?;
    assert!(!stored.iter().any(|message| {
        message.kind == MessageKind::OperatorPrompt
            && matches!(
                &message.body,
                holon::types::MessageBody::Text { text } if text == "hello after stop"
            )
    }));
    let queue_entries = runtime.storage().read_recent_queue_entries(10)?;
    assert!(queue_entries.is_empty());
    let state = runtime.storage().read_agent()?.expect("agent should exist");
    assert_eq!(state.pending, 0);

    server.abort();
    Ok(())
}

pub async fn stopped_status_includes_lifecycle_start_guidance() -> Result<()> {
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

    let payload: serde_json::Value = client
        .get(format!("{base}/api/agents/default/status"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(payload["agent"]["status"], "stopped");
    assert_eq!(payload["lifecycle"]["accepts_external_messages"], false);
    let lifecycle = payload["lifecycle"]
        .as_object()
        .expect("lifecycle must be a JSON object");
    for removed_field in [
        "resume_required",
        "wake_requires_resume",
        "resume_cli_hint",
        "resume_control_path",
    ] {
        assert!(!lifecycle.contains_key(removed_field));
    }
    assert!(payload["lifecycle"]["operator_hint"]
        .as_str()
        .unwrap_or_default()
        .contains("start before new prompts or wakes"));

    server.abort();
    Ok(())
}

pub async fn control_wake_rejects_stopped_agent_with_start_guidance() -> Result<()> {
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
        .post(format!("{base}/api/control/agents/default/wake"))
        .json(&serde_json::json!({ "reason": "check if alive" }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["code"], "agent_stopped");
    assert!(payload["error"]
        .as_str()
        .unwrap_or_default()
        .contains("wake does not override stopped"));
    assert!(payload["hint"]
        .as_str()
        .unwrap_or_default()
        .contains("holon agent start default"));

    let events = runtime.storage().read_recent_events(20)?;
    assert!(!events.iter().any(|event| event.kind == "wake_requested"));
    assert!(!events
        .iter()
        .any(|event| event.kind == "system_tick_emitted"));

    server.abort();
    Ok(())
}

pub async fn control_start_restores_live_runtime_loop_for_stopped_agent() -> Result<()> {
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

    let rejected = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "before start" }))
        .send()
        .await?;
    assert_eq!(rejected.status(), reqwest::StatusCode::CONFLICT);

    let started = client
        .post(format!("{base}/api/control/agents/default/control"))
        .json(&serde_json::json!({ "action": "start" }))
        .send()
        .await?;
    assert!(started.status().is_success());

    let accepted = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "after start" }))
        .send()
        .await?;
    assert!(accepted.status().is_success());

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(20)?;
        let briefs = runtime.storage().read_recent_briefs(10)?;
        let state = runtime.storage().read_agent()?.expect("agent should exist");
        Ok(messages.iter().any(|message| {
            message.kind == MessageKind::OperatorPrompt
                && matches!(
                    &message.body,
                    holon::types::MessageBody::Text { text } if text == "after start"
                )
        }) && briefs
            .iter()
            .any(|brief| brief.text.contains("route result"))
            && state.pending == 0
            && state.status != AgentStatus::Stopped)
    })
    .await?;

    server.abort();
    Ok(())
}

pub async fn daemon_shutdown_restart_preserves_public_agent_http_runnability() -> Result<()> {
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
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = reqwest::Client::new();

    let first = client
        .post(format!("{base}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "before shutdown" }))
        .send()
        .await?;
    assert!(first.status().is_success());

    wait_until(|| {
        let briefs = runtime.storage().read_recent_briefs(10)?;
        Ok(briefs
            .iter()
            .any(|brief| brief.text.contains("route result")))
    })
    .await?;

    host.shutdown().await?;
    server.abort();

    let persisted = runtime.storage().read_agent()?.expect("agent should exist");
    assert_ne!(persisted.status, AgentStatus::Stopped);

    let host2 =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("route result")))?;
    attach_default_workspace(&host2).await?;
    let runtime2 = host2.default_runtime().await?;
    let (base2, server2) = spawn_server_for_host(host2.clone()).await?;

    let second = client
        .post(format!("{base2}/api/control/agents/default/prompt"))
        .json(&serde_json::json!({ "text": "after restart" }))
        .send()
        .await?;
    assert!(second.status().is_success());

    wait_until(|| {
        let messages = runtime2.storage().read_recent_messages(20)?;
        let briefs = runtime2.storage().read_recent_briefs(10)?;
        let state = runtime2
            .storage()
            .read_agent()?
            .expect("agent should exist");
        Ok(messages.iter().any(|message| {
            message.kind == MessageKind::OperatorPrompt
                && matches!(
                    &message.body,
                    holon::types::MessageBody::Text { text } if text == "after restart"
                )
        }) && briefs
            .iter()
            .any(|brief| brief.text.contains("route result"))
            && state.status != AgentStatus::Stopped)
    })
    .await?;

    server2.abort();
    Ok(())
}

pub async fn runtime_status_route_reports_runtime_metadata() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let client = reqwest::Client::new();
    let response = ready_observer_get(
        client
            .get(format!("http://{addr}/api/control/runtime/status"))
            .bearer_auth("secret"),
    )
    .await?;
    assert!(response.status().is_success());
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["healthy"], true);
    assert_eq!(payload["home_dir"], config.home_dir.display().to_string());
    assert_eq!(
        payload["socket_path"],
        config.socket_path.display().to_string()
    );
    assert_eq!(
        payload["startup_surface"]["home_dir"],
        config.home_dir.display().to_string()
    );
    assert_eq!(
        payload["startup_surface"]["user_home_dir"],
        serde_json::to_value(
            config
                .user_home_dir
                .as_ref()
                .map(|path| path.display().to_string())
        )?
    );
    assert_eq!(
        payload["startup_surface"]["socket_path"],
        config.socket_path.display().to_string()
    );
    assert_eq!(
        payload["startup_surface"]["workspace_dir"],
        config.workspace_dir.display().to_string()
    );
    assert_eq!(
        payload["startup_surface"]["default_agent_id"],
        config.default_agent_id
    );
    assert_eq!(
        payload["startup_surface"]["callback_base_url"],
        config.callback_base_url
    );
    assert_eq!(
        payload["startup_surface"]["control_token_configured"],
        config.control_token.is_some()
    );
    assert_eq!(payload["startup_surface"]["control_auth_mode"], "auto");
    assert_eq!(
        payload["runtime_surface"]["model_default"],
        config.default_model.as_string()
    );
    assert!(payload["runtime_surface"]["model_fallbacks"]
        .as_array()
        .is_some());
    assert!(payload["runtime_surface"]["model_catalog"]
        .as_array()
        .is_some());
    assert_eq!(
        payload["runtime_surface"]["unknown_model_fallback_configured"],
        false
    );
    assert_eq!(
        payload["runtime_surface"]["runtime_max_output_tokens"],
        8192
    );
    assert_eq!(
        payload["runtime_surface"]["disable_provider_fallback"],
        false
    );
    assert!(payload.get("agent_model_overrides").is_none());
    assert!(payload["pid"].as_u64().unwrap_or_default() > 0);
    assert_eq!(payload["activity"]["state"], "idle");
    assert_eq!(payload["activity"]["active_agent_count"], 1);
    assert_eq!(payload["activity"]["active_task_count"], 0);
    assert_eq!(payload["activity"]["processing_agent_count"], 0);
    assert_eq!(payload["activity"]["waiting_agent_count"], 0);

    server.abort();
    Ok(())
}

pub async fn runtime_readiness_route_omits_activity_summary() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://{addr}/api/control/runtime/readiness"))
        .bearer_auth("secret")
        .send()
        .await?;
    assert!(response.status().is_success());
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["healthy"], true);
    assert_eq!(payload["home_dir"], config.home_dir.display().to_string());
    assert_eq!(
        payload["startup_surface"]["default_agent_id"],
        config.default_agent_id
    );
    assert_eq!(
        payload["runtime_surface"]["model_default"],
        config.default_model.as_string()
    );
    assert!(payload.get("activity").is_none());
    assert!(payload.get("last_failure").is_none());

    server.abort();
    Ok(())
}

async fn wait_for_runtime_config_reload(
    client: &Client,
    addr: SocketAddr,
    mutation_payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let reload_generation = mutation_payload["reload"]["requested_generation"]
        .as_u64()
        .expect("runtime config update should report a reload generation");
    assert!(reload_generation >= 1);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let reload_response = client
            .get(format!("http://{addr}/api/control/runtime/config"))
            .bearer_auth("secret")
            .send()
            .await?;
        assert!(reload_response.status().is_success());
        let reload_payload: serde_json::Value = reload_response.json().await?;
        if reload_payload["reload"]["completed_generation"]
            .as_u64()
            .is_some_and(|generation| generation >= reload_generation)
        {
            assert_eq!(reload_payload["reload"]["state"], "completed");
            return Ok(reload_payload);
        }
        assert_ne!(
            reload_payload["reload"]["state"], "failed",
            "runtime config reload generation {reload_generation} failed: {}",
            reload_payload["reload"]
        );
        assert!(
            Instant::now() < deadline,
            "runtime config reload generation {reload_generation} did not complete; last status: {}",
            reload_payload["reload"]
        );
        sleep(Duration::from_millis(25)).await;
    }
}

pub async fn runtime_config_disk_monitor_keys_reload_without_restart() -> Result<()> {
    use holon::{
        client::wire::{DaemonDiskSampleResult, DaemonDiskStorageRole, RuntimeHealthResponse},
        config::{DaemonDiskMonitorConfig, DaemonDiskThresholdSource},
    };
    use serde_json::json;

    let fixture = TestConfigBuilder::new().build();
    let config = fixture.config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    // Reload resolves the model from disk even when the test host uses a stub.
    std::fs::write(
        &config.config_file_path,
        serde_json::to_vec(&json!({
            "model": { "default": "ollama/qwen3:latest" }
        }))?,
    )?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let service = RuntimeServiceHandle::new(config)?;
    let router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = TestServerHandle::new(
        tokio::spawn(async move {
            axum::serve(listener, router).await?;
            Ok(())
        }),
        None,
    );
    let monitor = tokio::spawn({
        let service = service.clone();
        async move {
            let shutdown = service.shutdown_signal();
            host.run_daemon_disk_monitor(service, shutdown).await;
        }
    });

    let enabled = "runtime.daemon_disk_monitor_enabled";
    let interval = "runtime.daemon_disk_monitor_interval_secs";
    let bytes = "runtime.daemon_disk_warn_free_bytes";
    let percent = "runtime.daemon_disk_warn_free_percent";
    let legacy_bytes = "runtime.command_task_min_free_disk_bytes";
    let legacy_percent = "runtime.command_task_min_free_disk_percent";
    let defaults = DaemonDiskMonitorConfig::default();
    let legacy = DaemonDiskMonitorConfig {
        interval_secs: 120,
        warn_free_bytes: 1024,
        warn_free_percent: 1,
        warn_free_bytes_source: DaemonDiskThresholdSource::LegacyKey,
        warn_free_percent_source: DaemonDiskThresholdSource::LegacyKey,
        ..defaults
    };

    let client = Client::builder().timeout(Duration::from_secs(5)).build()?;
    for (updates, expected) in [
        (vec![], defaults),
        (
            vec![
                json!({"key": enabled, "value": false}),
                json!({"key": interval, "value": 120}),
                json!({"key": legacy_bytes, "value": 1024}),
                json!({"key": legacy_percent, "value": 1}),
            ],
            DaemonDiskMonitorConfig {
                enabled: false,
                ..legacy
            },
        ),
        (
            vec![
                json!({"key": enabled, "value": true}),
                json!({"key": bytes, "value": 0}),
                json!({"key": percent, "value": 0}),
            ],
            DaemonDiskMonitorConfig {
                warn_free_bytes: 0,
                warn_free_percent: 0,
                warn_free_bytes_source: DaemonDiskThresholdSource::NewKey,
                warn_free_percent_source: DaemonDiskThresholdSource::NewKey,
                ..legacy
            },
        ),
        (
            vec![
                json!({"key": bytes, "unset": true}),
                json!({"key": percent, "unset": true}),
            ],
            legacy,
        ),
        (
            vec![
                json!({"key": enabled, "unset": true}),
                json!({"key": interval, "unset": true}),
                json!({"key": legacy_bytes, "unset": true}),
                json!({"key": legacy_percent, "unset": true}),
            ],
            defaults,
        ),
    ] {
        if !updates.is_empty() {
            let payload: serde_json::Value = client
                .patch(format!("http://{addr}/api/control/runtime/config"))
                .bearer_auth("secret")
                .json(&json!({"updates": updates}))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let results = payload["results"].as_array().expect("update results");
            assert_eq!(results.len(), updates.len());
            for (result, update) in results.iter().zip(&updates) {
                assert_eq!(result["key"], update["key"]);
                assert_eq!(result["effect"], "accepted_reload_scheduled", "{result}");
            }
            assert_eq!(payload["changed"], true);
            wait_for_runtime_config_reload(&client, addr, &payload).await?;
        }

        // The monitor publishes config before the first sample on reload.
        // Wait for both the new settings and a sample with the new threshold.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let health: RuntimeHealthResponse = client
                .get(format!("http://{addr}/health"))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let matches = health.disk_monitor.as_ref().is_some_and(|status| {
                status.enabled == expected.enabled
                    && status.interval_secs == expected.interval_secs
                    && status.warn_free_bytes == expected.warn_free_bytes
                    && status.warn_free_bytes_source == expected.warn_free_bytes_source
                    && status.warn_free_percent == expected.warn_free_percent
                    && status.warn_free_percent_source == expected.warn_free_percent_source
                    && (!expected.enabled
                        || status.filesystems.iter().any(|fs| {
                            fs.roles.contains(&DaemonDiskStorageRole::RuntimeState)
                                && fs.result == DaemonDiskSampleResult::Ok
                                && fs.total_bytes.is_some_and(|total| {
                                    let threshold = if expected == defaults {
                                        (5 * 1024 * 1024 * 1024).min(total.div_ceil(10))
                                    } else {
                                        let percent = u128::from(total)
                                            * u128::from(expected.warn_free_percent);
                                        expected.warn_free_bytes.max(percent.div_ceil(100) as u64)
                                    };
                                    fs.threshold_bytes == Some(threshold)
                                })
                        }))
            });
            if matches {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected disk monitor {expected:?}; last /health response: {health:?}"
            );
            sleep(Duration::from_millis(25)).await;
        }
    }

    service.request_shutdown()?;
    monitor.await?;
    server.abort();
    Ok(())
}

pub async fn runtime_config_route_reads_and_updates_persisted_runtime_config() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let client = reqwest::Client::new();
    let read_response = client
        .get(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .send()
        .await?;
    assert!(read_response.status().is_success());
    let read_payload: serde_json::Value = read_response.json().await?;
    assert_eq!(read_payload["ok"], true);
    assert_eq!(
        read_payload["runtime_surface"]["model_default"],
        config.default_model.as_string()
    );

    let update_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "model.default", "value": "ollama/qwen3:latest" },
                { "key": "home_dir", "value": "/tmp/other-home" }
            ]
        }))
        .send()
        .await?;
    assert!(update_response.status().is_success());
    let update_payload: serde_json::Value = update_response.json().await?;
    assert_eq!(update_payload["ok"], true);
    assert_eq!(update_payload["changed"], false);
    assert_eq!(update_payload["results"][0]["key"], "model.default");
    assert_eq!(update_payload["results"][0]["effect"], "rejected");
    assert_eq!(update_payload["results"][1]["key"], "home_dir");
    assert_eq!(update_payload["results"][1]["effect"], "rejected");
    assert_eq!(
        update_payload["runtime_surface"]["model_default"],
        config.default_model.as_string()
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert_eq!(persisted.model.default, None);

    let valid_model_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "model.default", "value": "ollama/qwen3:latest" }
            ]
        }))
        .send()
        .await?;
    assert!(valid_model_response.status().is_success());
    let valid_model_payload: serde_json::Value = valid_model_response.json().await?;
    assert_eq!(valid_model_payload["changed"], true);
    assert_eq!(
        valid_model_payload["results"][0]["effect"],
        "accepted_reload_scheduled"
    );
    let reloaded_model_payload =
        wait_for_runtime_config_reload(&client, addr, &valid_model_payload).await?;
    assert_eq!(
        reloaded_model_payload["runtime_surface"]["model_default"],
        "ollama@default/qwen3:latest"
    );
    assert_eq!(
        host.config().default_model.as_string(),
        "ollama@default/qwen3:latest"
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert_eq!(
        persisted.model.default.as_deref(),
        Some("ollama@default/qwen3:latest")
    );

    let provider_config_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "providers.openai.auth.env", "value": "OPENAI_API_KEY_TEST" }
            ]
        }))
        .send()
        .await?;
    assert!(
        provider_config_response.status().is_success(),
        "valid provider config update failed: {:?}",
        provider_config_response.text().await?
    );
    let provider_config_payload: serde_json::Value = provider_config_response.json().await?;
    assert_eq!(provider_config_payload["changed"], true);
    assert_eq!(
        provider_config_payload["results"][0]["effect"],
        "accepted_reload_scheduled"
    );
    let reloaded_provider_payload =
        wait_for_runtime_config_reload(&client, addr, &provider_config_payload).await?;
    assert_eq!(
        reloaded_provider_payload["runtime_surface"]["providers"]
            .as_array()
            .and_then(|providers| providers.iter().find(|provider| provider["id"] == "openai"))
            .and_then(|provider| provider["credential_env"].as_str()),
        Some("OPENAI_API_KEY_TEST")
    );
    assert_eq!(
        reloaded_provider_payload["runtime_surface"]["providers"]
            .as_array()
            .and_then(|providers| providers.iter().find(|provider| provider["id"] == "openai"))
            .and_then(|provider| provider["configured_in_config"].as_bool()),
        Some(true)
    );

    let provider_remove_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "providers.openai", "unset": true }
            ]
        }))
        .send()
        .await?;
    assert!(
        provider_remove_response.status().is_success(),
        "provider config removal failed: {:?}",
        provider_remove_response.text().await?
    );
    let provider_remove_payload: serde_json::Value = provider_remove_response.json().await?;
    assert_eq!(provider_remove_payload["changed"], true);
    assert_eq!(
        provider_remove_payload["results"][0]["effect"],
        "accepted_reload_scheduled"
    );
    let reloaded_provider_remove_payload =
        wait_for_runtime_config_reload(&client, addr, &provider_remove_payload).await?;
    assert_eq!(
        reloaded_provider_remove_payload["runtime_surface"]["providers"]
            .as_array()
            .and_then(|providers| providers.iter().find(|provider| provider["id"] == "openai"))
            .and_then(|provider| provider["configured_in_config"].as_bool()),
        Some(false)
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert!(!persisted
        .providers
        .contains_key(&holon::config::ProviderId::parse("openai")?));

    let valid_cors_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "api.cors.enabled", "value": true },
                { "key": "api.cors.allowed_origins", "value": ["http://192.168.1.10:5173"] },
                { "key": "api.cors.allowed_methods", "value": ["GET", "POST"] },
                { "key": "api.cors.allowed_headers", "value": ["content-type", "authorization"] },
                { "key": "api.cors.allow_credentials", "value": false },
                { "key": "api.cors.max_age_seconds", "value": 120 }
            ]
        }))
        .send()
        .await?;
    assert!(
        valid_cors_response.status().is_success(),
        "valid api.cors update failed: {:?}",
        valid_cors_response.text().await?
    );
    let valid_cors_payload: serde_json::Value = valid_cors_response.json().await?;
    assert_eq!(valid_cors_payload["changed"], true);
    assert_eq!(
        valid_cors_payload["results"][0]["effect"],
        "accepted_reload_scheduled"
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert_eq!(persisted.api.cors.enabled, Some(true));
    assert_eq!(
        persisted.api.cors.allowed_origins,
        vec!["http://192.168.1.10:5173".to_string()]
    );
    assert_eq!(
        persisted.api.cors.allowed_methods,
        vec!["GET".to_string(), "POST".to_string()]
    );
    assert_eq!(
        persisted.api.cors.allowed_headers,
        vec!["content-type".to_string(), "authorization".to_string()]
    );
    assert_eq!(persisted.api.cors.allow_credentials, Some(false));
    assert_eq!(persisted.api.cors.max_age_seconds, Some(120));

    let valid_csrf_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                {
                    "key": "api.csrf.trusted_origins",
                    "value": ["https://admin.example:8443"]
                }
            ]
        }))
        .send()
        .await?;
    assert!(
        valid_csrf_response.status().is_success(),
        "valid api.csrf update failed: {:?}",
        valid_csrf_response.text().await?
    );
    let valid_csrf_payload: serde_json::Value = valid_csrf_response.json().await?;
    assert_eq!(valid_csrf_payload["changed"], true);
    assert_eq!(
        valid_csrf_payload["results"][0]["effect"],
        "accepted_reload_scheduled"
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert_eq!(
        persisted.api.csrf.trusted_origins,
        vec!["https://admin.example:8443".to_string()]
    );

    let valid_web_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "web.providers.review.kind", "value": "command" },
                { "key": "web.providers.review.command.argv", "value": ["echo", "{{query}}"] },
                { "key": "web.providers.review.output.format", "value": "json" }
            ]
        }))
        .send()
        .await?;
    assert!(
        valid_web_response.status().is_success(),
        "valid command provider update failed: {:?}",
        valid_web_response.text().await?
    );
    let valid_web_payload: serde_json::Value = valid_web_response.json().await?;
    assert_eq!(valid_web_payload["changed"], true);

    let invalid_web_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "model.default", "value": "openai/gpt-4.2" },
                { "key": "web.providers.review.kind", "value": "brave" }
            ]
        }))
        .send()
        .await?;
    assert!(invalid_web_response.status().is_success());
    let invalid_web_payload: serde_json::Value = invalid_web_response.json().await?;
    assert_eq!(invalid_web_payload["changed"], false);
    assert_eq!(invalid_web_payload["results"][0]["effect"], "rejected");
    assert_eq!(invalid_web_payload["results"][1]["effect"], "rejected");
    assert!(
        invalid_web_payload["results"][1]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("must not configure command.argv"),
        "unexpected invalid config reason: {invalid_web_payload}"
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert_eq!(
        persisted.model.default.as_deref(),
        Some("ollama@default/qwen3:latest")
    );
    assert_eq!(
        persisted
            .web
            .providers
            .get("review")
            .map(|provider| provider.kind.as_str()),
        Some("command")
    );

    let incomplete_decision_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                { "key": "decision.enabled", "value": true }
            ]
        }))
        .send()
        .await?;
    assert!(incomplete_decision_response.status().is_success());
    let incomplete_decision_payload: serde_json::Value =
        incomplete_decision_response.json().await?;
    assert_eq!(incomplete_decision_payload["changed"], false);
    assert_eq!(
        incomplete_decision_payload["results"][0]["effect"],
        "rejected"
    );
    assert!(
        incomplete_decision_payload["results"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("decision.enabled requires decision.model"),
        "unexpected incomplete decision config reason: {incomplete_decision_payload}"
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert_eq!(persisted.decision.enabled, None);

    let valid_decision_response = client
        .patch(format!("http://{addr}/api/control/runtime/config"))
        .bearer_auth("secret")
        .json(&serde_json::json!({
            "updates": [
                {
                    "key": "models.catalog",
                    "value": {
                        "openai/gpt-4o-mini": {
                            "capabilities": {
                                "decision": true
                            },
                            "decision_protocol": "open_ai_compatible"
                        }
                    }
                },
                { "key": "decision.model", "value": "openai/gpt-4o-mini" },
                { "key": "decision.enabled", "value": true },
                { "key": "decision.local_onnx.model_dir", "unset": true },
                { "key": "decision.local_onnx.checksum", "unset": true }
            ]
        }))
        .send()
        .await?;
    assert!(
        valid_decision_response.status().is_success(),
        "valid decision update failed: {:?}",
        valid_decision_response.text().await?
    );
    let valid_decision_payload: serde_json::Value = valid_decision_response.json().await?;
    assert_eq!(
        valid_decision_payload["changed"], true,
        "valid decision update payload: {valid_decision_payload}"
    );
    assert!(valid_decision_payload["results"]
        .as_array()
        .is_some_and(|results| results.len() == 5
            && results
                .iter()
                .all(|result| result["effect"] == "accepted_reload_scheduled")));
    let reloaded_decision_payload =
        wait_for_runtime_config_reload(&client, addr, &valid_decision_payload).await?;
    assert_eq!(
        reloaded_decision_payload["runtime_surface"]["decision"]["enabled"],
        true
    );
    assert_eq!(
        reloaded_decision_payload["runtime_surface"]["decision"]["model"],
        "openai/gpt-4o-mini"
    );
    assert_eq!(
        reloaded_decision_payload["runtime_surface"]["decision"]["local_onnx"]["model_dir"],
        serde_json::Value::Null
    );

    let persisted = load_persisted_config_at(&config.config_file_path)?;
    assert_eq!(persisted.decision.enabled, Some(true));
    assert_eq!(
        persisted.decision.model.as_deref(),
        Some("openai/gpt-4o-mini")
    );
    assert!(persisted.decision.local_onnx.is_none());

    server.abort();
    Ok(())
}

pub async fn cors_preflight_allows_default_localhost_origins() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let router: Router = http::router(AppState::for_tcp(host));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let client = reqwest::Client::new();
    for origin in [
        "http://localhost:5173",
        "https://localhost:5173",
        "http://127.0.0.1:3000",
        "http://[::1]:8080",
    ] {
        let allowed = client
            .request(
                reqwest::Method::OPTIONS,
                format!("http://{addr}/api/control/runtime/status"),
            )
            .header("origin", origin)
            .header("access-control-request-method", "GET")
            .header(
                "access-control-request-headers",
                "authorization,x-holon-expected-incarnation",
            )
            .send()
            .await?;
        assert!(allowed.status().is_success());
        assert_eq!(
            allowed
                .headers()
                .get("access-control-allow-origin")
                .and_then(|value| value.to_str().ok()),
            Some(origin)
        );
    }

    let denied = client
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/api/control/runtime/status"),
        )
        .header("origin", "http://evil.example")
        .header("access-control-request-method", "GET")
        .send()
        .await?;
    assert!(denied
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    // Actual responses expose the ETag and event contract headers so
    // cross-origin clients can revalidate and decode streams without degrading.
    let exposed = client
        .get(format!("http://{addr}/api/control/runtime/status"))
        .header("origin", "http://localhost:5173")
        .send()
        .await?;
    assert_eq!(
        exposed
            .headers()
            .get("access-control-expose-headers")
            .and_then(|value| value.to_str().ok()),
        Some(
            "etag,x-request-id,x-holon-agent-id,x-holon-agent-incarnation,x-holon-event-contract-version"
        )
    );

    server.abort();
    Ok(())
}

pub async fn cors_preflight_allows_default_put_credentials_route() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let router: Router = http::router(AppState::for_tcp(host));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let allowed = reqwest::Client::new()
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/api/control/runtime/credentials/test-profile"),
        )
        .header("origin", "http://localhost:5173")
        .header("access-control-request-method", "PUT")
        .header(
            "access-control-request-headers",
            "authorization,content-type",
        )
        .send()
        .await?;
    assert!(allowed.status().is_success());
    assert_eq!(
        allowed
            .headers()
            .get("access-control-allow-origin")
            .and_then(|value| value.to_str().ok()),
        Some("http://localhost:5173")
    );
    assert!(allowed
        .headers()
        .get("access-control-allow-methods")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|methods| methods.contains("PUT")));

    server.abort();
    Ok(())
}

pub async fn cors_preflight_respects_configured_origin() -> Result<()> {
    let mut config = test_config();
    config.api_cors = ApiCorsConfigFile {
        enabled: Some(true),
        allowed_origins: vec!["http://192.168.1.10:5173".to_string()],
        allowed_methods: vec!["GET".to_string(), "POST".to_string()],
        allowed_headers: vec!["content-type".to_string(), "authorization".to_string()],
        allow_credentials: Some(false),
        max_age_seconds: Some(600),
    };
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let router: Router = http::router(AppState::for_tcp(host));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let client = reqwest::Client::new();
    let allowed = client
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/api/control/runtime/status"),
        )
        .header("origin", "http://192.168.1.10:5173")
        .header("access-control-request-method", "GET")
        .header("access-control-request-headers", "authorization")
        .send()
        .await?;
    assert!(allowed.status().is_success());
    assert_eq!(
        allowed
            .headers()
            .get("access-control-allow-origin")
            .and_then(|value| value.to_str().ok()),
        Some("http://192.168.1.10:5173")
    );
    assert_eq!(
        allowed
            .headers()
            .get("access-control-max-age")
            .and_then(|value| value.to_str().ok()),
        Some("600")
    );

    let denied = client
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/api/control/runtime/status"),
        )
        .header("origin", "http://evil.example")
        .header("access-control-request-method", "GET")
        .send()
        .await?;
    assert!(denied
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    server.abort();
    Ok(())
}

pub async fn runtime_status_route_reports_waiting_activity_summary() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let runtime = host.default_runtime().await?;
    let _task = runtime
        .schedule_command_task(
            "daemon status wait".into(),
            CommandTaskSpec {
                cmd: "sleep 1".into(),
                workdir: None,
                shell: None,
                login: true,
                tty: false,
                yield_time_ms: 10,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::OperatorInstruction,
        )
        .await?;

    let client = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if !runtime.active_tasks(10).await?.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for background task to become visible");
        }
        sleep(Duration::from_millis(50)).await;
    }

    let response = ready_observer_get(
        client
            .get(format!("http://{addr}/api/control/runtime/status"))
            .bearer_auth("secret"),
    )
    .await?;
    assert!(response.status().is_success());
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["activity"]["state"], "waiting");
    assert!(
        payload["activity"]["active_task_count"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    assert!(
        payload["activity"]["waiting_agent_count"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );

    server.abort();
    Ok(())
}

pub async fn runtime_status_route_reports_last_runtime_failure_summary() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(RuntimeFailureProvider))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let runtime = host.default_runtime().await?;
    runtime
        .enqueue(holon::types::MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            holon::types::MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            holon::types::Priority::Normal,
            holon::types::MessageBody::Text {
                text: "trigger runtime failure".into(),
            },
        ))
        .await?;

    let client = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = ready_observer_get(
            client
                .get(format!("http://{addr}/api/control/runtime/status"))
                .bearer_auth("secret"),
        )
        .await?;
        let payload: serde_json::Value = response.json().await?;
        if payload.get("last_failure").is_some() && !payload["last_failure"].is_null() {
            assert_eq!(payload["last_failure"]["phase"], "runtime_turn");
            assert!(payload["last_failure"]["summary"]
                .as_str()
                .unwrap_or_default()
                .contains("provider transport broke"));
            assert_eq!(
                payload["last_failure"]["detail_hint"],
                "run `holon daemon logs` for details"
            );
            server.abort();
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for runtime status last_failure");
        }
        sleep(Duration::from_millis(50)).await;
    }
}

pub async fn runtime_shutdown_route_requests_shutdown() -> Result<()> {
    let config = test_config();
    std::fs::create_dir_all(&config.workspace_dir)?;
    init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    attach_default_workspace(&host).await?;
    let runtime_service = RuntimeServiceHandle::new(&config)?;
    let mut shutdown = runtime_service.shutdown_signal();
    let router: Router = http::router(AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ));
    let listener = TcpListener::bind(&config.http_addr).await?;
    let addr = connect_addr(listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok::<_, anyhow::Error>(())
    });

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://{addr}/api/control/runtime/shutdown"))
        .bearer_auth("secret")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert!(response.status().is_success());
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["shutdown_requested"], true);

    shutdown.changed().await?;
    assert!(*shutdown.borrow());

    server.abort();
    Ok(())
}

pub async fn control_prompt_attributes_oidc_user_identity() -> Result<()> {
    let test_config = TestConfigBuilder::new().build();
    let mut config = test_config.config().clone();
    config.auth.mode = holon::authentication::AuthenticationMode::Oidc;
    config.auth.oidc = Some(holon::authentication::OidcProviderConfig {
        issuer_url: "https://issuer.example.com".to_string(),
        client_id: "holon-test".to_string(),
        client_secret_env: None,
        redirect_uri: None,
    });
    let (host, base, server) = spawn_server_with_config(config).await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();
    let now = chrono::Utc::now();
    let auth = host.runtime_db().authentication();
    for (user_id, display_name) in [("oidc-user-one", Some("Alice")), ("oidc-user-two", None)] {
        auth.upsert_user(&holon::authentication::AuthUserRecord {
            user_id: user_id.to_string(),
            issuer: "https://issuer.example.com".to_string(),
            subject: format!("subject-{user_id}"),
            display_name: display_name.map(str::to_string),
            email: None,
            created_at: now,
            updated_at: now,
            disabled_at: None,
        })?;
    }
    let session_one = holon::oidc::issue_session(
        host.runtime_db(),
        &host.config().auth,
        "oidc-user-one",
        "oidc",
        now,
    )?;
    let session_two = holon::oidc::issue_session(
        host.runtime_db(),
        &host.config().auth,
        "oidc-user-two",
        "oidc",
        now,
    )?;

    let mut message_ids = Vec::new();
    for credential in [&session_one.credential, &session_two.credential] {
        let response = client
            .post(format!("{base}/api/control/agents/default/prompt"))
            .bearer_auth(credential)
            .json(&serde_json::json!({ "text": "hello attribution" }))
            .send()
            .await?;
        assert!(response.status().is_success());
        let accepted: serde_json::Value = response.json().await?;
        message_ids.push(
            accepted["message_id"]
                .as_str()
                .expect("control prompt should return message_id")
                .to_string(),
        );
    }

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(message_ids.iter().all(|message_id| {
            messages.iter().any(|message| {
                message.id == *message_id && message.kind == MessageKind::OperatorPrompt
            })
        }))
    })
    .await?;
    let messages = runtime.storage().read_recent_messages(10)?;
    let find = |message_id: &str| {
        messages
            .iter()
            .find(|message| message.id == message_id)
            .expect("enqueued message")
    };
    assert_eq!(
        find(&message_ids[0]).origin,
        MessageOrigin::Operator {
            actor_id: Some("oidc-user-one".into()),
            actor_display_name: Some("Alice".into()),
        }
    );
    assert_eq!(
        find(&message_ids[1]).origin,
        MessageOrigin::Operator {
            actor_id: Some("oidc-user-two".into()),
            // No name claims: the stable user id is the visible fallback.
            actor_display_name: Some("oidc-user-two".into()),
        }
    );
    server.abort();
    Ok(())
}

pub async fn control_prompt_local_credentials_keep_control_identity() -> Result<()> {
    let data_dir = tempdir()?;
    let workspace_dir = tempdir()?;
    let config = test_config_with_paths(
        data_dir.path().to_path_buf(),
        workspace_dir.path().to_path_buf(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    let (host, base, server) = spawn_server_with_config(config).await?;
    let runtime = host.default_runtime().await?;
    let client = reqwest::Client::new();

    let exchange = client
        .post(format!("{base}/api/auth/session/exchange"))
        .header(reqwest::header::ORIGIN, &base)
        .json(&serde_json::json!({ "credential": "secret" }))
        .send()
        .await?;
    assert_eq!(exchange.status(), reqwest::StatusCode::OK);
    let session_cookie_credential = exchange
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("session exchange should set the session cookie")
        .split(';')
        .next()
        .and_then(|pair| pair.split_once('='))
        .map(|(_, value)| value.to_string())
        .expect("session cookie should carry a credential");
    let exchange_body: serde_json::Value = exchange.json().await?;
    assert!(
        exchange_body.get("credential").is_none(),
        "browser session exchange must not return a reusable credential"
    );

    let mut message_ids = Vec::new();
    for credential in [session_cookie_credential.as_str(), "secret"] {
        let response = client
            .post(format!("{base}/api/control/agents/default/prompt"))
            .bearer_auth(credential)
            .json(&serde_json::json!({ "text": "hello local" }))
            .send()
            .await?;
        assert!(response.status().is_success());
        let accepted: serde_json::Value = response.json().await?;
        message_ids.push(
            accepted["message_id"]
                .as_str()
                .expect("control prompt should return message_id")
                .to_string(),
        );
    }

    wait_until(|| {
        let messages = runtime.storage().read_recent_messages(10)?;
        Ok(message_ids
            .iter()
            .all(|message_id| messages.iter().any(|message| message.id == *message_id)))
    })
    .await?;
    let messages = runtime.storage().read_recent_messages(10)?;
    for message_id in &message_ids {
        let message = messages
            .iter()
            .find(|message| message.id == *message_id)
            .expect("enqueued message");
        assert_eq!(
            message.origin,
            MessageOrigin::Operator {
                actor_id: Some("control".into()),
                actor_display_name: None,
            }
        );
    }
    server.abort();
    Ok(())
}

pub async fn auth_native_session_exchange_returns_reusable_session_and_logout_revokes_it(
) -> Result<()> {
    let data_dir = tempdir()?;
    let workspace_dir = tempdir()?;
    let config = test_config_with_paths(
        data_dir.path().to_path_buf(),
        workspace_dir.path().to_path_buf(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();

    let exchange = client
        .post(format!("{base}/api/auth/session/exchange/native"))
        .json(&serde_json::json!({ "credential": "secret" }))
        .send()
        .await?;
    assert_eq!(exchange.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = exchange.json().await?;
    let credential = payload["credential"]
        .as_str()
        .expect("native exchange should return a session credential");
    assert_ne!(credential, "secret");
    assert_eq!(payload["user_id"], serde_json::json!("local-static-token"));

    let authenticated = client
        .get(format!("{base}/api/auth/session/me"))
        .bearer_auth(credential)
        .send()
        .await?;
    assert_eq!(authenticated.status(), reqwest::StatusCode::OK);

    let logout = client
        .post(format!("{base}/api/auth/session/logout"))
        .bearer_auth(credential)
        .send()
        .await?;
    assert_eq!(logout.status(), reqwest::StatusCode::NO_CONTENT);

    let revoked = client
        .get(format!("{base}/api/auth/session/me"))
        .bearer_auth(credential)
        .send()
        .await?;
    assert_eq!(revoked.status(), reqwest::StatusCode::UNAUTHORIZED);
    let error: serde_json::Value = revoked.json().await?;
    assert_eq!(error["code"], serde_json::json!("auth_required"));
    server.abort();
    Ok(())
}

pub async fn native_oidc_ticket_requires_matching_verifier_without_consuming_on_failure(
) -> Result<()> {
    let test_config = TestConfigBuilder::new().build();
    let mut config = test_config.config().clone();
    config.auth.mode = holon::authentication::AuthenticationMode::Oidc;
    config.auth.oidc = Some(holon::authentication::OidcProviderConfig {
        issuer_url: "https://issuer.example.com".into(),
        client_id: "holon-test".into(),
        client_secret_env: None,
        redirect_uri: None,
    });
    let (host, base, server) = spawn_server_with_config(config).await?;
    let now = chrono::Utc::now();
    host.runtime_db()
        .authentication()
        .upsert_user(&holon::authentication::AuthUserRecord {
            user_id: "native-user".into(),
            issuer: "https://issuer.example.com".into(),
            subject: "native-subject".into(),
            display_name: None,
            email: None,
            created_at: now,
            updated_at: now,
            disabled_at: None,
        })?;
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    host.runtime_db()
        .authentication()
        .insert_bootstrap_credential(&holon::authentication::BootstrapCredentialRecord {
            credential_digest: holon::authentication::digest_secret("native-ticket"),
            user_id: Some("native-user".into()),
            scope: "native-session:E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
            created_at: now,
            expires_at: now + chrono::Duration::minutes(2),
            consumed_at: None,
            revoked_at: None,
        })?;
    let client = reqwest::Client::new();
    let missing_proof = client
        .get(format!("{base}/api/auth/oidc/native/start?state=app-state"))
        .send()
        .await?;
    assert_eq!(missing_proof.status(), reqwest::StatusCode::BAD_REQUEST);
    for client_name in ["ios", "android"] {
        let missing_proof = client
            .get(format!("{base}/api/auth/oidc/native/start"))
            .query(&[("state", "app-state"), ("client", client_name)])
            .send()
            .await?;
        assert_eq!(missing_proof.status(), reqwest::StatusCode::BAD_REQUEST);
        for method in ["plain", "s256", "S512", ""] {
            let response = client
                .get(format!("{base}/api/auth/oidc/native/start"))
                .query(&[
                    ("state", "app-state"),
                    ("client", client_name),
                    (
                        "code_challenge",
                        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
                    ),
                    ("code_challenge_method", method),
                ])
                .send()
                .await?;
            assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
            assert!(response.text().await?.contains("only supports S256"));
        }
    }
    for client_name in ["unknown", "", "IOS", "run.holon.ios://oidc/callback"] {
        let response = client
            .get(format!("{base}/api/auth/oidc/native/start"))
            .query(&[
                ("state", "app-state"),
                (
                    "code_challenge",
                    "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
                ),
                ("client", client_name),
            ])
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        assert!(response
            .text()
            .await?
            .contains("unsupported native OIDC client"));
    }
    for proof in [
        None,
        Some("wrong-verifier-with-valid-length-abcdefghijklm"),
        Some("short"),
    ] {
        let response = client
            .post(format!("{base}/api/auth/session/exchange/native"))
            .json(&serde_json::json!({ "credential": "native-ticket", "native_verifier": proof }))
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.json::<serde_json::Value>().await?["code"],
            "auth_required"
        );
    }
    let body = serde_json::json!({ "credential": "native-ticket", "native_verifier": verifier });
    let response = client
        .post(format!("{base}/api/auth/session/exchange/native"))
        .json(&body)
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let credential = response.json::<serde_json::Value>().await?["credential"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        client
            .get(format!("{base}/api/auth/session/me"))
            .bearer_auth(credential)
            .send()
            .await?
            .status(),
        reqwest::StatusCode::OK
    );
    assert_eq!(
        client
            .post(format!("{base}/api/auth/session/exchange/native"))
            .json(&body)
            .send()
            .await?
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    server.abort();
    Ok(())
}

pub async fn auth_session_me_returns_oidc_user_identity() -> Result<()> {
    let test_config = TestConfigBuilder::new().build();
    let mut config = test_config.config().clone();
    config.auth.mode = holon::authentication::AuthenticationMode::Oidc;
    config.auth.oidc = Some(holon::authentication::OidcProviderConfig {
        issuer_url: "https://issuer.example.com".to_string(),
        client_id: "holon-test".to_string(),
        client_secret_env: None,
        redirect_uri: None,
    });
    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let now = chrono::Utc::now();
    host.runtime_db()
        .authentication()
        .upsert_user(&holon::authentication::AuthUserRecord {
            user_id: "oidc-user-one".to_string(),
            issuer: "https://issuer.example.com".to_string(),
            subject: "subject-oidc-user-one".to_string(),
            display_name: Some("Alice".to_string()),
            email: None,
            created_at: now,
            updated_at: now,
            disabled_at: None,
        })?;
    let session = holon::oidc::issue_session(
        host.runtime_db(),
        &host.config().auth,
        "oidc-user-one",
        "oidc",
        now,
    )?;

    let denied = client
        .get(format!("{base}/api/auth/session/me"))
        .send()
        .await?;
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);

    let response = client
        .get(format!("{base}/api/auth/session/me"))
        .bearer_auth(&session.credential)
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["ok"], serde_json::json!(true));
    assert_eq!(payload["user_id"], serde_json::json!("oidc-user-one"));
    assert_eq!(payload["display_name"], serde_json::json!("Alice"));
    assert_eq!(payload["auth_method"], serde_json::json!("oidc"));
    server.abort();
    Ok(())
}

pub async fn auth_session_me_returns_local_control_identity() -> Result<()> {
    let data_dir = tempdir()?;
    let workspace_dir = tempdir()?;
    let config = test_config_with_paths(
        data_dir.path().to_path_buf(),
        workspace_dir.path().to_path_buf(),
        "127.0.0.1:0".into(),
        ControlAuthMode::Required,
    );
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();

    let response = client
        .get(format!("{base}/api/auth/session/me"))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let payload: serde_json::Value = response.json().await?;
    assert_eq!(payload["user_id"], serde_json::json!("control"));
    assert_eq!(payload["display_name"], serde_json::json!(null));
    assert_eq!(payload["auth_method"], serde_json::json!("local_control"));
    server.abort();
    Ok(())
}

pub async fn external_trigger_list_returns_retained_records_fingerprints_and_pagination(
) -> Result<()> {
    let (_host, base, server) = spawn_server().await?;
    let client = reqwest::Client::new();

    let first: serde_json::Value = client
        .post(format!("{base}/api/control/agents/default/reset-callback"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let second: serde_json::Value = client
        .post(format!("{base}/api/control/agents/default/reset-callback"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let first_id = first["external_trigger_id"].as_str().unwrap().to_string();
    let second_id = second["external_trigger_id"].as_str().unwrap().to_string();

    let list: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/default/external-triggers"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let items = list["items"].as_array().expect("items array").clone();
    assert_eq!(items.len(), 2);
    let by_id = |id: &str| {
        items
            .iter()
            .find(|item| item["external_trigger_id"] == id)
            .unwrap_or_else(|| panic!("trigger {id} missing from list"))
            .clone()
    };
    assert_eq!(by_id(&second_id)["status"], "active");
    assert_eq!(by_id(&first_id)["status"], "revoked");
    assert!(by_id(&first_id)["revoked_at"].is_string());
    for item in &items {
        assert_eq!(item.as_object().expect("item object").len(), 6);
        assert!(item.get("token").is_none());
        assert!(item.get("token_hash").is_none());
        assert!(item.get("trigger_url").is_none());
        let fingerprint = item["token_fingerprint"].as_str().expect("fingerprint");
        assert_eq!(fingerprint.len(), 16);
        assert!(fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_eq!(item["delivery_mode"], "wake_hint");
        assert!(item["created_at"].is_string());
    }

    let active_fingerprint = by_id(&second_id)["token_fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    let filtered: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/default/external-triggers?fingerprint={active_fingerprint}"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let filtered_items = filtered["items"].as_array().unwrap().clone();
    assert_eq!(filtered_items.len(), 1);
    assert_eq!(filtered_items[0]["external_trigger_id"], second_id.as_str());

    let miss: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/default/external-triggers?fingerprint=0000000000000000"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(miss["items"].as_array().unwrap().len(), 0);
    assert!(miss.get("next_cursor").is_none());

    let page_one: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/default/external-triggers?limit=1"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page_one["items"].as_array().unwrap().len(), 1);
    let page_one_id = page_one["items"][0]["external_trigger_id"]
        .as_str()
        .unwrap()
        .to_string();
    let cursor = page_one["next_cursor"].as_str().expect("next cursor");
    let page_two: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/default/external-triggers?limit=1&cursor={cursor}"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page_two["items"].as_array().unwrap().len(), 1);
    let page_two_id = page_two["items"][0]["external_trigger_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(page_one_id, page_two_id);
    assert!({ [first_id.as_str(), second_id.as_str()] }.contains(&page_one_id.as_str()));
    assert!({ [first_id.as_str(), second_id.as_str()] }.contains(&page_two_id.as_str()));
    assert!(page_two.get("next_cursor").is_none());

    for invalid in [
        "limit=101",
        "limit=0",
        "fingerprint=XYZ",
        "fingerprint=0123456789abcdef0",
        "cursor=zz",
    ] {
        let rejected = client
            .get(format!(
                "{base}/api/control/agents/default/external-triggers?{invalid}"
            ))
            .send()
            .await?;
        assert_eq!(
            rejected.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{invalid}"
        );
    }

    let unknown_agent = client
        .get(format!(
            "{base}/api/control/agents/does-not-exist/external-triggers"
        ))
        .send()
        .await?;
    assert_eq!(unknown_agent.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    Ok(())
}

async fn check_trigger_admission(
    client: &reqwest::Client,
    base: &str,
    id: &str,
    expected: u16,
) -> Result<()> {
    let path = format!("{base}/api/control/agents/default/external-triggers");
    for request in [
        client.get(&path),
        client.post(format!("{path}/ensure")),
        client.post(format!("{path}/{id}/reveal")),
    ] {
        let response = request.send().await?;
        assert_eq!(response.status().as_u16(), expected);
        if expected != 200 {
            let body = response.text().await?;
            assert!(!body.contains("/api/callbacks/") && !body.contains("\"token\""));
        }
    }
    Ok(())
}

pub async fn external_trigger_reveal_uses_control_admission() -> Result<()> {
    let client = reqwest::Client::new();
    let (host, base, server) = spawn_server().await?;
    let (cap, _) = host
        .default_runtime()
        .await?
        .ensure_control_external_trigger()
        .await?;
    check_trigger_admission(&client, &base, &cap.external_trigger_id, 200).await?;
    server.abort();

    #[cfg(unix)]
    {
        let config = TestConfigBuilder::new()
            .with_control_token("secret")
            .build_retained();
        let (host, socket, server) = spawn_unix_server(config).await?;
        let (cap, _) = host
            .default_runtime()
            .await?
            .ensure_control_external_trigger()
            .await?;
        let local = reqwest::Client::builder().unix_socket(socket).build()?;
        check_trigger_admission(&local, "http://localhost", &cap.external_trigger_id, 200).await?;
        server.abort();
    }

    let mut remote = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    remote.http_addr = "0.0.0.0:0".into();
    let (host, base, server) = spawn_server_with_config(remote).await?;
    let (cap, _) = host
        .default_runtime()
        .await?
        .ensure_control_external_trigger()
        .await?;
    let id = &cap.external_trigger_id;
    check_trigger_admission(&client, &base, id, 401).await?;
    let exchange = client
        .post(format!("{base}/api/auth/session/exchange"))
        .header(reqwest::header::ORIGIN, &base)
        .json(&serde_json::json!({"credential":"secret"}))
        .send()
        .await?
        .error_for_status()?;
    let cookie = exchange.headers()[reqwest::header::SET_COOKIE]
        .to_str()?
        .split(';')
        .next()
        .unwrap();
    let session = cookie.split_once('=').unwrap().1;
    for (name, value, status) in [
        ("authorization", "Bearer invalid".to_owned(), 401),
        ("authorization", "Bearer secret".to_owned(), 200),
        ("authorization", format!("Bearer {session}"), 200),
        ("cookie", cookie.to_owned(), 200),
    ] {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(name, value.parse()?);
        headers.insert(reqwest::header::ORIGIN, base.parse()?);
        let authenticated = reqwest::Client::builder()
            .default_headers(headers)
            .build()?;
        check_trigger_admission(&authenticated, &base, id, status).await?;
    }
    server.abort();

    let config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let capability: serde_json::Value = client
        .post(format!("{base}/api/control/agents/default/reset-callback"))
        .bearer_auth("secret")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let trigger_id = capability["external_trigger_id"]
        .as_str()
        .unwrap()
        .to_string();

    let missing = client
        .post(format!(
            "{base}/api/control/agents/default/external-triggers/{trigger_id}/reveal"
        ))
        .send()
        .await?;
    assert_eq!(missing.status(), reqwest::StatusCode::UNAUTHORIZED);
    let wrong = client
        .post(format!(
            "{base}/api/control/agents/default/external-triggers/{trigger_id}/reveal"
        ))
        .bearer_auth("not-the-control-token")
        .send()
        .await?;
    assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED);

    let revealed_response = client
        .post(format!(
            "{base}/api/control/agents/default/external-triggers/{trigger_id}/reveal"
        ))
        .bearer_auth("secret")
        .send()
        .await?;
    assert_eq!(revealed_response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        revealed_response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let revealed: serde_json::Value = revealed_response.json().await?;
    assert_eq!(revealed.as_object().unwrap().len(), 4);
    assert_eq!(revealed["external_trigger_id"], trigger_id.as_str());
    assert_eq!(revealed["delivery_mode"], "wake_hint");
    let token = revealed["token"].as_str().expect("plain token").to_string();
    assert!(!token.is_empty());
    assert_eq!(revealed["trigger_url"], capability["trigger_url"]);
    assert!(revealed["trigger_url"]
        .as_str()
        .unwrap()
        .ends_with(&format!("/api/callbacks/wake/{token}")));

    let repeated: serde_json::Value = client
        .post(format!(
            "{base}/api/control/agents/default/external-triggers/{trigger_id}/reveal"
        ))
        .bearer_auth("secret")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(repeated, revealed);

    let list_after: serde_json::Value = client
        .get(format!(
            "{base}/api/control/agents/default/external-triggers"
        ))
        .bearer_auth("secret")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let item = list_after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["external_trigger_id"] == trigger_id.as_str())
        .expect("active trigger still listed")
        .clone();
    assert_eq!(item["status"], "active");

    server.abort();
    Ok(())
}

pub async fn external_trigger_reveal_is_target_scoped_and_read_only() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    host.create_named_agent("alpha", None).await?;
    let (a, _) = host
        .get_operator_agent("alpha")
        .await?
        .ensure_control_external_trigger()
        .await?;
    let (b, _) = host
        .default_runtime()
        .await?
        .ensure_control_external_trigger()
        .await?;
    let store = host.runtime_db().external_triggers();
    let current = store.active_default_for_agent("default")?.unwrap();
    assert_eq!(current.external_trigger_id, b.external_trigger_id);
    let mut record = current.clone();
    let token = "synthetic-non-default";
    let url = b
        .trigger_url
        .replace(current.token.as_deref().unwrap(), token);
    record.external_trigger_id = "trigger_non_default".into();
    record.token = Some(token.into());
    record.token_hash = holon::callbacks::hash_callback_token(token);
    record.created_at = current.created_at - chrono::Duration::seconds(1);
    // The active-default uniqueness fence allows one active trigger per agent, so
    // retire the default record before inserting the synthetic non-default one.
    let mut retired = current.clone();
    retired.status = holon::types::ExternalTriggerStatus::Revoked;
    retired.revoked_at = Some(current.created_at);
    store.upsert(&retired)?;
    store.upsert(&record)?;
    assert!(store.active_default_for_agent("default")?.as_ref() == Some(&record));
    let client = reqwest::Client::new();
    let path = format!("{base}/api/control/agents/default/external-triggers");
    for caller in [None, Some("alpha"), Some("default")] {
        for (id, expected) in [
            (&record.external_trigger_id, 200),
            (&a.external_trigger_id, 404),
        ] {
            let mut request = client.post(format!("{path}/{id}/reveal"));
            if let Some(name) = caller {
                request = request.header("x-holon-caller-agent-id", name);
            }
            let response = request.send().await?;
            assert_eq!(response.status().as_u16(), expected);
            if expected == 200 {
                assert_eq!(
                    response.headers()[reqwest::header::CACHE_CONTROL],
                    "no-store"
                );
                let body: serde_json::Value = response.json().await?;
                assert_eq!(body["external_trigger_id"], record.external_trigger_id);
                assert!(body["token"] == token);
                assert!(body["trigger_url"] == url);
            } else {
                assert!(!response.text().await?.contains("/api/callbacks/"));
            }
        }
    }
    assert!(
        store
            .for_agent_and_id("default", &record.external_trigger_id)?
            .as_ref()
            == Some(&record)
    );
    assert!(store.active_default_for_agent("default")?.as_ref() == Some(&record));
    record.token = None;
    store.upsert(&record)?;
    let unavailable = client
        .post(format!("{path}/{}/reveal", record.external_trigger_id))
        .send()
        .await?;
    assert_eq!(unavailable.status(), 409);
    let body: serde_json::Value = unavailable.json().await?;
    assert_eq!(body["code"], "token_unavailable");
    assert!(!body.to_string().contains(token));
    assert!(store
        .for_agent_and_id("default", &record.external_trigger_id)?
        .unwrap()
        .token
        .is_none());
    assert!(store
        .for_agent_and_id("default", &a.external_trigger_id)?
        .is_none());
    server.abort();
    Ok(())
}

pub async fn external_trigger_reveal_rejects_revoked_unknown_and_cross_agent_targets() -> Result<()>
{
    let config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let first: serde_json::Value = client
        .post(format!("{base}/api/control/agents/default/reset-callback"))
        .bearer_auth("secret")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let second: serde_json::Value = client
        .post(format!("{base}/api/control/agents/default/reset-callback"))
        .bearer_auth("secret")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let revoked_id = first["external_trigger_id"].as_str().unwrap().to_string();
    let active_id = second["external_trigger_id"].as_str().unwrap().to_string();

    let revoked = client
        .post(format!(
            "{base}/api/control/agents/default/external-triggers/{revoked_id}/reveal"
        ))
        .bearer_auth("secret")
        .send()
        .await?;
    assert_eq!(revoked.status(), reqwest::StatusCode::CONFLICT);
    let revoked_body: serde_json::Value = revoked.json().await?;
    assert_eq!(revoked_body["code"], "trigger_not_active");
    assert_eq!(revoked_body["external_trigger_id"], revoked_id.as_str());

    let unknown = client
        .post(format!(
            "{base}/api/control/agents/default/external-triggers/trigger-does-not-exist/reveal"
        ))
        .bearer_auth("secret")
        .send()
        .await?;
    assert_eq!(unknown.status(), reqwest::StatusCode::NOT_FOUND);

    let unknown_agent = client
        .post(format!(
            "{base}/api/control/agents/does-not-exist/external-triggers/{active_id}/reveal"
        ))
        .bearer_auth("secret")
        .send()
        .await?;
    assert_eq!(unknown_agent.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    Ok(())
}

pub async fn external_trigger_ensure_revoke_and_loopback_flag_cover_idempotency() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    let (_host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let ensure_path = format!("{base}/api/control/agents/default/external-triggers/ensure");
    let list_path = format!("{base}/api/control/agents/default/external-triggers");
    let revoke_path = format!("{base}/api/control/agents/default/external-triggers/revoke");

    // The plain-text URL is returned exactly once and never cached.
    let first = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(first.status(), reqwest::StatusCode::OK);
    assert_eq!(
        first
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let first_body: serde_json::Value = first.json().await?;
    assert_eq!(first_body["ok"], true);
    assert_eq!(first_body["agent_id"], "default");
    assert_eq!(first_body["status"], "active");
    assert_eq!(first_body["delivery_mode"], "wake_hint");
    assert!(first_body["created"].is_boolean());
    let trigger_url = first_body["trigger_url"].as_str().unwrap().to_string();
    assert!(trigger_url.contains("/api/callbacks/wake/"));

    // A repeated ensure reuses the same capability idempotently.
    let second = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(second.status(), reqwest::StatusCode::OK);
    assert_eq!(
        second
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let second_body: serde_json::Value = second.json().await?;
    assert_eq!(second_body["created"], false);
    assert_eq!(second_body["trigger_url"], trigger_url.as_str());
    assert_eq!(
        second_body["external_trigger_id"],
        first_body["external_trigger_id"]
    );

    // The sanitized read surface never carries the URL, token, or full hash.
    let list = client.get(&list_path).bearer_auth("secret").send().await?;
    assert_eq!(list.status(), reqwest::StatusCode::OK);
    let list_body: serde_json::Value = list.json().await?;
    assert_eq!(list_body["callback_base_url_is_loopback"], true);
    let items = list_body["items"].as_array().unwrap().clone();
    assert!(!items.is_empty());
    let serialized = list_body.to_string();
    assert!(!serialized.contains("trigger_url"), "{serialized}");
    assert!(!serialized.contains(&trigger_url), "{serialized}");
    assert!(!serialized.contains("token_hash"), "{serialized}");

    // Empty-body revoke deactivates the current default and stays idempotent.
    let revoked = client
        .post(&revoke_path)
        .bearer_auth("secret")
        .send()
        .await?;
    assert_eq!(revoked.status(), reqwest::StatusCode::OK);
    let revoked_body: serde_json::Value = revoked.json().await?;
    assert_eq!(
        revoked_body["revoked"]["external_trigger_id"],
        first_body["external_trigger_id"]
    );
    assert_eq!(revoked_body["revoked"]["status"], "revoked");

    let revoked_again = client
        .post(&revoke_path)
        .bearer_auth("secret")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(revoked_again.status(), reqwest::StatusCode::OK);
    let revoked_again_body: serde_json::Value = revoked_again.json().await?;
    assert!(revoked_again_body["revoked"].is_null());

    // An explicit unknown or foreign id answers 404, not a silent null.
    let missing = client
        .post(&revoke_path)
        .bearer_auth("secret")
        .json(&serde_json::json!({"external_trigger_id": "trigger-does-not-exist"}))
        .send()
        .await?;
    let missing_status = missing.status();
    let missing_body: serde_json::Value = missing.json().await?;
    assert_eq!(
        missing_status,
        reqwest::StatusCode::NOT_FOUND,
        "explicit unknown id must 404, body: {missing_body}"
    );

    // A later ensure provisions a fresh capability with a new token.
    let third = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(third.status(), reqwest::StatusCode::OK);
    let third_body: serde_json::Value = third.json().await?;
    assert_eq!(third_body["created"], true);
    assert_ne!(
        third_body["trigger_url"].as_str(),
        Some(trigger_url.as_str())
    );

    server.abort();
    Ok(())
}

pub async fn external_trigger_agent_caller_scope_and_capability_fail_closed() -> Result<()> {
    use holon::types::{
        AgentCapabilityFamily, AgentCapabilityPolicyRecord, AgentCapabilityPolicyRule,
        AgentPolicyEffect,
    };

    let config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = reqwest::Client::new();
    let ensure_path = format!("{base}/api/control/agents/default/external-triggers/ensure");
    let list_path = format!("{base}/api/control/agents/default/external-triggers");

    let unauthenticated = client
        .post(&ensure_path)
        .header("x-holon-caller-agent-id", "default")
        .send()
        .await?;
    assert_eq!(unauthenticated.status(), reqwest::StatusCode::UNAUTHORIZED);

    // The explicit target is independent of the declaration.
    let foreign = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .header("x-holon-caller-agent-id", "other-agent")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(foreign.status(), reqwest::StatusCode::OK);
    let foreign_body: serde_json::Value = foreign.json().await?;
    assert_eq!(foreign_body["ok"], true);

    let foreign_list = client
        .get(&list_path)
        .bearer_auth("secret")
        .header("x-holon-caller-agent-id", "other-agent")
        .send()
        .await?;
    assert_eq!(foreign_list.status(), reqwest::StatusCode::OK);

    // An empty declaration fails closed instead of falling back to operator.
    let empty = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .header("x-holon-caller-agent-id", "")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(empty.status(), reqwest::StatusCode::BAD_REQUEST);

    let repeated = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .header("x-holon-caller-agent-id", "default")
        .header("x-holon-caller-agent-id", "other-agent")
        .send()
        .await?;
    assert_eq!(repeated.status(), reqwest::StatusCode::BAD_REQUEST);

    // A target whose policy denies the ExternalTrigger family is rejected.
    let policy = |revision: u64, effect: AgentPolicyEffect| AgentCapabilityPolicyRecord {
        agent_id: "default".into(),
        revision,
        rules: vec![AgentCapabilityPolicyRule {
            family: AgentCapabilityFamily::ExternalTrigger,
            effect,
        }],
        created_at: "2026-12-01T00:00:00Z".parse().unwrap(),
    };
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy(1, AgentPolicyEffect::Deny))?;
    let denied = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .header("x-holon-caller-agent-id", "default")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    let denied_body: serde_json::Value = denied.json().await?;
    assert_eq!(denied_body["code"], "capability_denied");
    assert_eq!(denied_body["target_agent_id"], "default");

    // A policy-permitted agent caller manages its own trigger end to end.
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy(2, AgentPolicyEffect::Allow))?;
    let allowed = client
        .post(&ensure_path)
        .bearer_auth("secret")
        .header("x-holon-caller-agent-id", "default")
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(allowed.status(), reqwest::StatusCode::OK);
    assert_eq!(
        allowed
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let allowed_body: serde_json::Value = allowed.json().await?;
    assert_eq!(allowed_body["ok"], true);
    assert!(allowed_body["trigger_url"].is_string());

    server.abort();
    Ok(())
}

// ---------------------------------------------------------------------------
// #4845: `holon agent delete` routes private parent-supervised children
// through the shared safe cleanup admission on the same control-plane route
// and client the CLI uses.
// ---------------------------------------------------------------------------

/// Provider that keeps the child turn running until released, so the shared
/// admission can be exercised while the child holds an active task.
struct HeldChildTurnProvider {
    release: Arc<Semaphore>,
}

#[async_trait]
impl AgentProvider for HeldChildTurnProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let _permit = self.release.acquire().await.expect("held child permit");
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![ModelBlock::Text {
                text: "held child result".into(),
            }],
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 5,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

fn local_client_for(base: &str, caller: Option<&str>) -> Result<LocalClient> {
    let mut config = test_config();
    config.http_addr = base.trim_start_matches("http://").to_string();
    LocalClient::new(config)?.with_caller_agent_id(caller.map(str::to_string))
}

fn assert_delete_forbidden(error: &anyhow::Error, expected_fragment: &str) {
    let message = format!("{error:#}");
    let http_error = error.downcast_ref::<LocalHttpError>().unwrap_or_else(|| {
        panic!("delete admission error should be a local HTTP error, got: {message}")
    });
    assert!(
        http_error.has_code("agent_delete_forbidden"),
        "expected agent_delete_forbidden, got: {message}"
    );
    assert!(
        message.contains(expected_fragment),
        "expected {expected_fragment:?} in: {message}"
    );
}

/// Invoke a reusable subagent on the default runtime and return its agent id
/// together with the handle of the parent runtime for follow-up polling.
async fn invoke_subagent(
    host: &RuntimeHost,
) -> Result<(String, holon::runtime::RuntimeHandle, String)> {
    attach_default_workspace(host).await?;
    let runtime = host.default_runtime().await?;
    let resolution = runtime
        .resolve_agent_model_request("InvokeAgent", None)
        .await?;
    let receipt = runtime
        .agent_invocation_service()
        .invoke(holon::types::InvokeAgentRequest {
            target: holon::types::InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: holon::types::ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(resolution),
            },
            message: "shared admission fixture".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await?;
    Ok((
        receipt.agent_id,
        runtime,
        receipt.task_handle.task_id.clone(),
    ))
}

/// Wait until the subagent task reached the expected status.
async fn wait_for_task_status(
    runtime: &holon::runtime::RuntimeHandle,
    task_id: &str,
    status: holon::types::TaskStatus,
) -> Result<()> {
    wait_until_async_for(Duration::from_secs(30), || {
        let runtime = runtime.clone();
        let task_id = task_id.to_string();
        let status = status.clone();
        async move {
            Ok(runtime
                .task_record(&task_id)
                .await?
                .is_some_and(|record| record.status == status))
        }
    })
    .await
}

/// Invoke a reusable subagent and wait for its task to complete; the child is
/// retained and idle afterwards.
async fn invoke_completed_subagent(host: &RuntimeHost) -> Result<String> {
    let (agent_id, runtime, task_id) = invoke_subagent(host).await?;
    wait_for_task_status(&runtime, &task_id, holon::types::TaskStatus::Completed).await?;
    Ok(agent_id)
}

pub async fn control_agent_delete_cli_shared_admission_matches_tool_entry() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("done")))?;
    let child_id = invoke_completed_subagent(&host).await?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;

    // Explicit target B with no declaration, declared A (default), declared B,
    // and declared C (unrelated-agent) all observe the exact same read-only
    // preflight verdict without mutating or waking B (#5526).
    let client = local_client_for(&base, Some("default"))?;
    let detail = client.agent_detail(&child_id).await?;
    let incarnation = detail.identity.incarnation;
    assert!(detail.identity.parent_agent_id.is_some());
    host.unload_runtime(&child_id).await;
    for declared in [
        None,
        Some("default"),
        Some(child_id.as_str()),
        Some("unrelated-agent"),
    ] {
        let pre = local_client_for(&base, declared)?
            .preflight_agent_cleanup(&child_id, incarnation)
            .await?;
        assert!(pre.ok);
        assert_eq!(
            pre.preflight.verdict,
            holon::types::AgentCleanupPreflightVerdict::Eligible,
            "declared={declared:?}"
        );
        assert!(pre.preflight.safe_to_submit);
        assert!(
            host.try_get_loaded_runtime(&child_id).await.is_none(),
            "preflight must keep unloaded target unloaded (declared={declared:?})"
        );
    }

    // Matching declared caller (the default agent supervises the child): the
    // shared admission accepts and stays silent about the caller.
    let first = client
        .delete_agent_supervised(&child_id, incarnation)
        .await?;
    assert_eq!(first.created, true);
    assert_eq!(first.job.agent_id, child_id);
    assert!(first.caller_supervision_warning.is_none());

    // Idempotent repeat with declared C (unrelated-agent), declared B (target
    // itself), and no declaration all return the exact same persistent job.
    let mismatched = local_client_for(&base, Some("unrelated-agent"))?;
    let second = mismatched
        .delete_agent_supervised(&child_id, incarnation)
        .await?;
    assert_eq!(second.created, false);
    assert_eq!(second.job.deletion_id, first.job.deletion_id);
    assert!(
        second
            .caller_supervision_warning
            .as_deref()
            .is_some_and(|warning| warning.contains("unrelated-agent")),
        "expected a caller supervision warning, got: {:?}",
        second.caller_supervision_warning
    );

    let self_declared = local_client_for(&base, Some(&child_id))?
        .delete_agent_supervised(&child_id, incarnation)
        .await?;
    assert_eq!(self_declared.created, false);
    assert_eq!(self_declared.job.deletion_id, first.job.deletion_id);

    // No declaration at all behaves identically apart from the warning.
    let undeclared = local_client_for(&base, None)?;
    let third = undeclared
        .delete_agent_supervised(&child_id, incarnation)
        .await?;
    assert_eq!(third.job.deletion_id, first.job.deletion_id);
    assert!(third.caller_supervision_warning.is_none());

    // Preflight after admission reports existing_job with the same deletion_id.
    let pre_existing = undeclared
        .preflight_agent_cleanup(&child_id, incarnation)
        .await?;
    assert_eq!(
        pre_existing.preflight.verdict,
        holon::types::AgentCleanupPreflightVerdict::ExistingJob
    );
    assert_eq!(
        pre_existing
            .preflight
            .existing_job
            .as_ref()
            .map(|j| j.deletion_id.as_str()),
        Some(first.job.deletion_id.as_str())
    );

    // An explicitly malformed declaration (repeated header) fails closed at
    // the control plane for both preflight and delete.
    let raw = Client::new();
    let malformed_preflight = raw
        .get(format!(
            "{base}/api/control/agents/{child_id}/cleanup-preflight?expected_incarnation={incarnation}"
        ))
        .header("x-holon-caller-agent-id", "default")
        .header("x-holon-caller-agent-id", "default")
        .send()
        .await?;
    assert_eq!(
        malformed_preflight.status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    // Missing, non-numeric, negative, and unknown query parameters must return
    // structured 400 ErrorResponse JSON (never raw Axum plain-text rejection).
    for bad_query in [
        "".to_string(),
        "?expected_incarnation=abc".to_string(),
        "?expected_incarnation=-1".to_string(),
        format!("?expected_incarnation={incarnation}&extra=1"),
    ] {
        let resp = raw
            .get(format!(
                "{base}/api/control/agents/{child_id}/cleanup-preflight{bad_query}"
            ))
            .send()
            .await?;
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "query={bad_query}"
        );
        let body: serde_json::Value = resp.json().await?;
        assert_eq!(body["ok"], false, "query={bad_query}, body={body}");
        assert_eq!(
            body["code"], "invalid_argument",
            "query={bad_query}, body={body}"
        );
    }
    let malformed = raw
        .delete(format!("{base}/api/control/agents/{child_id}"))
        .header("x-holon-caller-agent-id", "default")
        .header("x-holon-caller-agent-id", "default")
        .json(&serde_json::json!({ "expected_incarnation": incarnation }))
        .send()
        .await?;
    assert_eq!(malformed.status(), reqwest::StatusCode::BAD_REQUEST);

    server.abort();

    // Unauthenticated preflight with missing/invalid query must return 401
    // (control auth runs before query parameter parsing).
    let auth_config = TestConfigBuilder::new()
        .with_control_token("secret")
        .build_retained();
    let (_auth_host, auth_base, auth_server) = spawn_server_with_config(auth_config).await?;
    for bad_query in [
        "",
        "?expected_incarnation=abc",
        "?expected_incarnation=1&x=2",
    ] {
        let unauth = raw
            .get(format!(
                "{auth_base}/api/control/agents/default/cleanup-preflight{bad_query}"
            ))
            .send()
            .await?;
        assert_eq!(
            unauth.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "unauthenticated query={bad_query} must return 401 before query parsing"
        );
    }
    auth_server.abort();
    Ok(())
}

pub async fn control_agent_delete_cli_shared_admission_rejects_unsafe_targets() -> Result<()> {
    // Non-private targets never enter the shared admission.
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("done")))?;
    attach_default_workspace(&host).await?;
    host.create_named_agent("cli-shared-public-target", None)
        .await?;
    let (base, server) = spawn_server_for_host(host.clone()).await?;
    let client = local_client_for(&base, None)?;
    let public_error = client
        .delete_agent_supervised("cli-shared-public-target", 1)
        .await
        .unwrap_err();
    assert_delete_forbidden(&public_error, "safe cleanup only applies");
    server.abort();

    // Stale incarnations are rejected instead of deleting a recreated target.
    let stale_host =
        RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("done")))?;
    let stale_child = invoke_completed_subagent(&stale_host).await?;
    let (stale_base, stale_server) = spawn_server_for_host(stale_host.clone()).await?;
    let stale_client = local_client_for(&stale_base, None)?;
    let stale_incarnation = stale_client
        .agent_detail(&stale_child)
        .await?
        .identity
        .incarnation;
    let stale_error = stale_client
        .delete_agent_supervised(&stale_child, stale_incarnation + 7)
        .await
        .unwrap_err();
    assert_delete_forbidden(&stale_error, "incarnation");
    stale_server.abort();

    // Active execution keeps refusing at the CLI-shared entry exactly like
    // the DeleteAgent tool entry.
    let release = Arc::new(Semaphore::new(0));
    let held_host = RuntimeHost::new_with_provider(
        test_config(),
        Arc::new(HeldChildTurnProvider {
            release: release.clone(),
        }),
    )?;
    let (held_child, held_runtime, held_task) = invoke_subagent(&held_host).await?;
    wait_for_task_status(&held_runtime, &held_task, holon::types::TaskStatus::Running).await?;
    let (held_base, held_server) = spawn_server_for_host(held_host.clone()).await?;
    let held_client = local_client_for(&held_base, None)?;
    let held_incarnation = held_client
        .agent_detail(&held_child)
        .await?
        .identity
        .incarnation;
    let running_preflight = held_client
        .preflight_agent_cleanup(&held_child, held_incarnation)
        .await?;
    assert_eq!(
        running_preflight.preflight.verdict,
        holon::types::AgentCleanupPreflightVerdict::Blocked
    );
    assert!(!running_preflight.preflight.safe_to_submit);
    let running_error = held_client
        .delete_agent_supervised(&held_child, held_incarnation)
        .await
        .unwrap_err();
    assert!(
        running_error
            .downcast_ref::<LocalHttpError>()
            .is_some_and(|error| error.has_code("agent_delete_forbidden")),
        "running child refusal should stay an admission error, got: {running_error:#}"
    );
    release.add_permits(1);
    held_server.abort();
    Ok(())
}

// ===== #4976: real-daemon offline constructor-quarantine samples =====

/// Real `holon serve` boots against a seeded current-schema database prove
/// the startup constructor bulkhead end to end (#4976): a strictly
/// referenced input-evidence record that is missing without a prune
/// tombstone isolates exactly one agent — non-default or default — while
/// the daemon still reaches serving readiness and healthy agents stay
/// usable. The authenticated control status and the persisted v2
/// quarantine summary report the same entry, and a quarantined default
/// surfaces the `NoActiveDefaultAgent` warning instead of taking the node
/// down.
#[cfg(unix)]
pub async fn real_daemon_offline_non_default_constructor_quarantine_keeps_serving() -> Result<()> {
    offline_daemon_sample("isolated-local", true).await
}

#[cfg(unix)]
pub async fn real_daemon_offline_default_constructor_quarantine_keeps_serving() -> Result<()> {
    offline_daemon_sample("default", true).await?;
    offline_daemon_sample("default", false).await
}

/// #5036: external structural damage to the shared queue relation is class A
/// global infrastructure damage (#4976). Startup must fail closed before the
/// daemon binds any listener instead of reporting a pre-server success and
/// deferring a queue failure to the degraded management route.
#[cfg(unix)]
pub async fn real_daemon_offline_queue_schema_damage_fails_before_listening() -> Result<()> {
    for damage in [
        QueueSchemaDamage::DropTable,
        QueueSchemaDamage::MissingColumn("agent_id"),
        QueueSchemaDamage::MissingColumn("status"),
        QueueSchemaDamage::MissingColumn("payload_json"),
    ] {
        offline_daemon_queue_schema_damage_fails_before_listening(&damage, QUEUE_SCHEMA_AGENT_ID)
            .await?;
    }
    Ok(())
}

#[cfg(unix)]
pub async fn real_daemon_offline_queue_schema_damage_fails_without_resolved_default() -> Result<()>
{
    offline_daemon_queue_schema_damage_fails_before_listening(
        &QueueSchemaDamage::MissingColumn("payload_json"),
        "missing-default",
    )
    .await
}

#[cfg(unix)]
const QUEUE_SCHEMA_AGENT_ID: &str = "selected-a";

#[cfg(unix)]
#[derive(Clone, Copy)]
enum QueueSchemaDamage {
    DropTable,
    MissingColumn(&'static str),
}

#[cfg(unix)]
impl QueueSchemaDamage {
    fn apply(&self, db: &rusqlite::Connection) -> rusqlite::Result<()> {
        match self {
            Self::DropTable => db.execute_batch("DROP TABLE queue_entries"),
            Self::MissingColumn(column) => db.execute_batch(&format!(
                "ALTER TABLE queue_entries RENAME COLUMN {column} TO fixture_renamed_{column}"
            )),
        }
    }

    fn expected_error(&self) -> String {
        match self {
            Self::DropTable => "no such table: queue_entries".into(),
            Self::MissingColumn(column) => format!("no such column: {column}"),
        }
    }
}

#[cfg(unix)]
async fn offline_daemon_queue_schema_damage_fails_before_listening(
    damage: &QueueSchemaDamage,
    default_agent_id: &str,
) -> Result<()> {
    use anyhow::{ensure, Context as _};
    use holon::types::{QueueEntryRecord, QueueEntryStatus};
    use rusqlite::OpenFlags;
    use std::{fs, io::ErrorKind, process::Stdio};

    const TOKEN: &str = "fixture-control-token";
    const API_KEY: &str = "offline-fixture-key";
    const EVIDENCE_BODY: &str = "pending before queue schema damage";
    const AGENT: &str = QUEUE_SCHEMA_AGENT_ID;
    let home = tempdir()?;
    let path = home.path();
    let mut config = TestConfigBuilder::new()
        .with_data_dir(path.to_path_buf())
        .with_workspace_dir(path.join("workspace"))
        .with_control_token(TOKEN)
        .build_retained();
    let db_path = config.runtime_db_path();
    let queued_message_id = {
        let host =
            RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("fixture")))?;
        host.create_public_named_agent(AGENT, None, None, None)
            .await?;
        let runtime = host.get_or_create_agent(AGENT).await?;
        let input = runtime
            .storage()
            .commit_message_evidence(&MessageEnvelope::new(
                AGENT,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: EVIDENCE_BODY.into(),
                },
            ))?;
        let now = chrono::Utc::now();
        host.runtime_db()
            .queue_entries()
            .upsert(&QueueEntryRecord {
                message_id: input.id.clone(),
                agent_id: AGENT.into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            })?;
        drop(runtime);
        host.shutdown().await?;
        input.id
    };
    config.default_agent_id = default_agent_id.into();
    config.default_agent_explicitly_configured = true;
    {
        let db = rusqlite::Connection::open(&db_path)?;
        let busy: i64 = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        ensure!(busy == 0, "could not checkpoint the fixture");
        damage.apply(&db)?;
    }
    {
        // The same gate `daemon start` and `holon serve` run before binding
        // listeners must reject the damaged schema instead of deferring.
        let error = holon::daemon::prepare_runtime_before_server(&config)
            .expect_err("queue schema damage unexpectedly passed pre-server preparation");
        let expected_error = damage.expected_error();
        ensure!(
            error
                .chain()
                .any(|cause| cause.to_string().contains(&expected_error)),
            "expected {expected_error} from pre-server preparation, got {error:#}"
        );
    }
    fs::create_dir_all(path.join("ui"))?;
    fs::write(path.join("ui/index.html"), "offline-queue-schema-fixture")?;
    fs::write(path.join("control.token"), TOKEN)?;
    let address = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .to_string();
    let log_path = path.join("serve.log");
    let log = fs::File::create(&log_path)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon"))
        .kill_on_drop(true)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", path)
        .env("HOLON_HOME", path)
        .env("HOLON_WORKSPACE_DIR", path.join("workspace"))
        .env("HOLON_SOCKET_PATH", path.join("run/control.sock"))
        .env("HOLON_AGENT_ID", default_agent_id)
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env("OPENAI_API_KEY", API_KEY)
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9")
        .current_dir(path)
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
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?;

    let check = tokio::time::timeout_at(deadline, async {
        loop {
            match tokio::net::TcpStream::connect(&address).await {
                Ok(_) => anyhow::bail!("holon serve accepted a TCP connection"),
                Err(error) if error.kind() == ErrorKind::ConnectionRefused => {}
                Err(error) => return Err(error).context("probing holon serve listener"),
            }
            if let Some(status) = child.try_wait()? {
                ensure!(
                    status.code().is_some_and(|code| code != 0),
                    "expected a nonzero exit code from holon serve, got {status}"
                );
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    })
    .await
    .context("holon serve did not exit within 60 seconds")
    .and_then(|check| check);
    if check.is_err() && child.try_wait()?.is_none() {
        child.kill().await?;
    }
    let log = fs::read_to_string(&log_path)?;
    ensure!(
        [EVIDENCE_BODY, TOKEN, API_KEY]
            .into_iter()
            .all(|value| !log.contains(value)),
        "startup log exposed fixture evidence or credentials"
    );
    check.with_context(|| log.clone())?;
    ensure!(
        !log.contains("serving_ready") && !log.contains("Holon listening on"),
        "holon serve reported readiness or bound its listener"
    );
    ensure!(
        !log.to_ascii_lowercase()
            .contains("queue-degraded management mode"),
        "queue schema damage entered the degraded management route: {log}"
    );
    let expected_error = damage.expected_error();
    ensure!(
        log.contains(&expected_error),
        "startup log did not identify queue schema damage: {log}"
    );
    // Fail-closed: a startup that never served must not repair or further
    // damage the shared database.
    {
        let db = rusqlite::Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        match damage {
            QueueSchemaDamage::DropTable => {
                let has_table: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                                   WHERE name='queue_entries' AND type='table')",
                    [],
                    |row| row.get(0),
                )?;
                ensure!(
                    !has_table,
                    "queue_entries reappeared after the failed startup"
                );
            }
            QueueSchemaDamage::MissingColumn(column) => {
                let (expected, value): (String, String) = match *column {
                    "agent_id" => (
                        AGENT.into(),
                        db.query_row(
                            "SELECT fixture_renamed_agent_id FROM queue_entries WHERE message_id=?1",
                            [&queued_message_id],
                            |row| row.get(0),
                        )?,
                    ),
                    "status" => (
                        "queued".into(),
                        db.query_row(
                            "SELECT fixture_renamed_status FROM queue_entries WHERE message_id=?1",
                            [&queued_message_id],
                            |row| row.get(0),
                        )?,
                    ),
                    "payload_json" => (
                        queued_message_id.clone(),
                        db.query_row(
                            "SELECT json_extract(fixture_renamed_payload_json, '$.message_id')
                             FROM queue_entries WHERE message_id=?1",
                            [&queued_message_id],
                            |row| row.get(0),
                        )?,
                    ),
                    other => anyhow::bail!("unsupported damage column: {other}"),
                };
                ensure!(
                    value == expected,
                    "failed startup mutated the queued entry: {value}"
                );
            }
        }
        let identities: i64 = db.query_row("SELECT COUNT(*) FROM agent_identities", [], |row| {
            row.get(0)
        })?;
        ensure!(identities >= 1, "failed startup dropped the fixture agents");
    }
    match fs::read(path.join("run/quarantine-summary.json")) {
        Ok(bytes) => {
            let summary: serde_json::Value = serde_json::from_slice(&bytes)?;
            let current = &summary["current"];
            ensure!(
                summary["version"] == 2
                    && current["entries"].as_array().is_some_and(Vec::is_empty)
                    && current["omitted_entries"] == 0,
                "expected no quarantine entries in the v2 summary"
            );
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("reading quarantine summary"),
    }
    Ok(())
}

#[cfg(unix)]
pub async fn real_daemon_start_retains_queue_degraded_management() -> Result<()> {
    offline_daemon_queue_recovery_write_failure_sample(true).await
}

#[cfg(unix)]
pub async fn real_daemon_offline_queue_recovery_write_failure_keeps_management_available(
) -> Result<()> {
    offline_daemon_queue_recovery_write_failure_sample(false).await
}

#[cfg(unix)]
async fn offline_daemon_queue_recovery_write_failure_sample(via_daemon_start: bool) -> Result<()> {
    use anyhow::{ensure, Context as _};
    use holon::types::{QueueEntryRecord, QueueEntryStatus};
    use serde_json::{json, Value};
    use tokio::time::timeout;

    const TOKEN: &str = "fixture-control-token";
    const A: &str = "selected-a";
    const B: &str = "healthy-b";
    let home = tempdir()?;
    let path = home.path();
    let config = TestConfigBuilder::new()
        .with_data_dir(path.to_path_buf())
        .with_workspace_dir(path.join("workspace"))
        .with_control_token(TOKEN)
        .build_retained();
    let db_path = config.runtime_db_path();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("fixture")))?;
    for agent_id in [A, B] {
        host.create_public_named_agent(agent_id, None, None, None)
            .await?;
    }
    let runtime = host.get_or_create_agent(A).await?;
    let input = runtime
        .storage()
        .commit_message_evidence(&MessageEnvelope::new(
            A,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "pending before queue failure".into(),
            },
        ))?;
    let now = chrono::Utc::now();
    let queued = QueueEntryRecord {
        message_id: input.id,
        agent_id: A.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    host.runtime_db().queue_entries().upsert(&queued)?;
    drop(runtime);
    host.shutdown().await?;
    drop(host);

    let db = rusqlite::Connection::open(&db_path)?;
    // Keep the table readable. Fail the actual orphan-claim recovery
    // UPDATE, without producing an ACK or making the fixture DB corrupt.
    db.execute_batch(
        "CREATE TRIGGER fixture_fail_queue_update BEFORE UPDATE ON queue_entries
         BEGIN SELECT RAISE(ABORT, 'fixture queue update failure'); END",
    )?;
    let expected_status = "dequeued";
    let expected_failure = "queue_recovery_write_failed_unknown_scope";
    let queue_rows = || -> Result<Vec<(String, String, String, String)>> {
        let mut stmt = db.prepare(
            "SELECT message_id, agent_id, status, payload_json FROM queue_entries ORDER BY message_id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    };
    let before = queue_rows()?;
    ensure!(before
        .iter()
        .any(|row| row.0 == queued.message_id && row.2 == expected_status));
    let quarantine_summary = || -> Result<Option<Vec<u8>>> {
        match std::fs::read(path.join("run/quarantine-summary.json")) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("reading quarantine summary"),
        }
    };
    let quarantine_before = quarantine_summary()?;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;
    let (mut child, address, log) = if via_daemon_start {
        (
            None,
            prepare_offline_fixture_daemon(path, TOKEN)?,
            path.join("run/daemon.log"),
        )
    } else {
        let (child, address, log) =
            spawn_offline_fixture_daemon(path, A, TOKEN, OFFLINE_PROVIDER_URL)?;
        (Some(child), address, log)
    };
    let check = async {
        let launch_pid = if let Some(child) = child.as_mut() {
            wait_for_offline_fixture_ready(child, &client, &address).await?;
            None
        } else {
            let run_launch = |action: &str| {
                let mut command = offline_fixture_daemon_command(path, A, OFFLINE_PROVIDER_URL);
                command.args(["daemon", action, "--json", "--start-timeout", "20"]);
                add_offline_fixture_serve_args(&mut command, &address);
                command
            };
            let mut last_pid = Value::Null;
            for (action, creates_process) in [("start", true), ("start", false), ("restart", true)]
            {
                let output =
                    timeout(Duration::from_secs(45), run_launch(action).output()).await??;
                let envelope: Value =
                    serde_json::from_slice(&output.stdout).with_context(|| {
                        format!(
                            "daemon {action} stderr: {}",
                            String::from_utf8_lossy(&output.stderr)
                        )
                    })?;
                ensure!(
                    output.status.code() == Some(holon::daemon_cli::exit_codes::BLOCKED.into()),
                    "{envelope}"
                );
                ensure!(envelope["status"] == "blocked", "{envelope}");
                ensure!(
                    envelope["error"]["code"] == "startup_queue_failure",
                    "{envelope}"
                );
                let data = &envelope["data"];
                ensure!(
                    data["ok"] == false && data["healthy"] == false,
                    "{envelope}"
                );
                ensure!(
                    data["state"] == "degraded" && data["control_connectivity"] == true,
                    "{envelope}"
                );
                ensure!(
                    data["startup_queue_failure"] == expected_failure,
                    "{envelope}"
                );
                ensure!(data["process_created"] == creates_process, "{envelope}");
                ensure!(data["pid"].is_u64(), "{envelope}");
                ensure!((data["pid"] != last_pid) == creates_process, "{envelope}");
                last_pid = data["pid"].clone();
            }
            Some(last_pid)
        };
        let base = format!("http://{address}");
        for endpoint in ["status", "readiness"] {
            let url = format!("{base}/api/control/runtime/{endpoint}");
            let unauthenticated = client.get(&url).send().await?;
            ensure!(unauthenticated.status() == reqwest::StatusCode::UNAUTHORIZED);
            let status: Value = client
                .get(&url)
                .bearer_auth(TOKEN)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            ensure!(
                status["healthy"] == false,
                "degraded mode claimed health: {status}"
            );
            ensure!(
                status["startup_queue_failure"] == expected_failure,
                "{status}"
            );
            if let Some(pid) = &launch_pid {
                ensure!(&status["pid"] == pid, "{status}");
            }
        }
        client
            .get(format!("{base}/api/control/runtime/config"))
            .bearer_auth(TOKEN)
            .send()
            .await?
            .error_for_status()?;
        let (default_status, default_body) =
            request_status_retrying_transient_busy(&client, &format!("{base}/api/status"), TOKEN)
                .await?;
        ensure!(
            default_status == reqwest::StatusCode::SERVICE_UNAVAILABLE,
            "{default_status} {default_body}"
        );
        ensure!(
            default_body.to_string().contains(A),
            "{default_status} {default_body}"
        );
        for agent_id in [A, B] {
            let response = client
                .post(format!("{base}/api/control/agents/{agent_id}/prompt"))
                .bearer_auth(TOKEN)
                .json(&json!({"text": "must not be accepted"}))
                .send()
                .await?;
            ensure!(response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE);
        }
        ensure!(
            queue_rows()? == before,
            "degraded daemon modified durable queue records"
        );
        ensure!(
            quarantine_summary()? == quarantine_before,
            "queue failure was recorded as named quarantine"
        );
        if let Some(child) = child.as_mut() {
            client
                .post(format!("{base}/api/control/runtime/shutdown"))
                .bearer_auth(TOKEN)
                .send()
                .await?
                .error_for_status()?;
            ensure!(timeout(Duration::from_secs(10), child.wait())
                .await??
                .success());
        } else {
            let output = stop_offline_fixture_daemon(path, A).await?;
            ensure!(
                output.status.success(),
                "daemon stop: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        ensure!(
            queue_rows()? == before,
            "shutdown modified durable queue records"
        );
        ensure!(
            quarantine_summary()? == quarantine_before,
            "shutdown persisted queue failure as named quarantine"
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if check.is_err() {
        if let Some(child) = child.as_mut() {
            let _ = child.kill().await;
        } else {
            let _ = stop_offline_fixture_daemon(path, A).await;
        }
    }
    check.with_context(|| {
        format!(
            "queue degradation daemon log:\n{}",
            std::fs::read_to_string(log).unwrap_or_default()
        )
    })
}

#[cfg(unix)]
pub async fn real_daemon_offline_shared_db_corruption_fails_before_listening() -> Result<()> {
    use anyhow::{ensure, Context as _};
    use rusqlite::{Error as SqliteError, ErrorCode, OpenFlags};
    use std::{
        fs,
        io::{ErrorKind, Seek, SeekFrom, Write},
        process::Stdio,
    };

    const TOKEN: &str = "fixture-control-token";
    const API_KEY: &str = "offline-fixture-key";
    const EVIDENCE_BODY: &str = "historical corruption fixture input";
    let home = tempdir()?;
    let home = home.path();
    let workspace = home.join("workspace");
    let config = TestConfigBuilder::new()
        .with_data_dir(home.to_path_buf())
        .with_workspace_dir(workspace.clone())
        .with_control_token(TOKEN)
        .build_retained();
    let db_path = config.runtime_db_path();
    let evidence_id = {
        let (host, _, server) = spawn_server_with_config(config.clone()).await?;
        let runtime = host.get_or_create_agent("default").await?;
        let evidence = runtime
            .storage()
            .commit_message_evidence(&MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: EVIDENCE_BODY.into(),
                },
            ))?;
        server.abort();
        host.shutdown().await?;
        evidence.id
    };
    {
        let db = rusqlite::Connection::open(&db_path)?;
        let busy: i64 = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        ensure!(busy == 0, "could not checkpoint the fixture");
    }
    {
        // Page one's B-tree is shared schema state. Leave the SQLite file
        // signature intact, but make the page type invalid.
        let mut db = fs::OpenOptions::new().write(true).open(&db_path)?;
        db.seek(SeekFrom::Start(100))?;
        db.write_all(&[0])?;
    }
    let require_corrupt = || -> Result<()> {
        let error = holon::daemon::prepare_runtime_before_server(&config)
            .expect_err("shared database corruption unexpectedly passed pre-server preparation");
        ensure!(
            error.chain().any(|cause| matches!(
                cause.downcast_ref::<SqliteError>(),
                Some(SqliteError::SqliteFailure(code, _)) if code.code == ErrorCode::DatabaseCorrupt
            )),
            "expected SQLite DatabaseCorrupt, got {error:#}"
        );
        Ok(())
    };
    require_corrupt().context("before launching holon serve")?;

    fs::create_dir_all(home.join("ui"))?;
    fs::write(home.join("ui/index.html"), "offline-quarantine-fixture")?;
    fs::write(home.join("control.token"), TOKEN)?;
    let address = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .to_string();
    let log_path = home.join("serve.log");
    let log = fs::File::create(&log_path)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon"))
        .kill_on_drop(true)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .env("HOLON_WORKSPACE_DIR", &workspace)
        .env("HOLON_SOCKET_PATH", home.join("run/control.sock"))
        .env("HOLON_AGENT_ID", "default")
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env("OPENAI_API_KEY", API_KEY)
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9")
        .current_dir(home)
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
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?;

    let check = tokio::time::timeout_at(deadline, async {
        loop {
            match tokio::net::TcpStream::connect(&address).await {
                Ok(_) => anyhow::bail!("holon serve accepted a TCP connection"),
                Err(error) if error.kind() == ErrorKind::ConnectionRefused => {}
                Err(error) => return Err(error).context("probing holon serve listener"),
            }
            if let Some(status) = child.try_wait()? {
                ensure!(
                    status.code().is_some_and(|code| code != 0),
                    "expected a nonzero exit code from holon serve, got {status}"
                );
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    })
    .await
    .context("holon serve did not exit within 60 seconds")
    .and_then(|check| check);
    if check.is_err() && child.try_wait()?.is_none() {
        child.kill().await?;
    }
    let log = fs::read_to_string(&log_path)?;
    ensure!(
        [evidence_id.as_str(), EVIDENCE_BODY, TOKEN, API_KEY]
            .into_iter()
            .all(|value| !log.contains(value)),
        "startup log exposed fixture evidence or credentials"
    );
    check.with_context(|| log.clone())?;
    ensure!(
        !log.contains("serving_ready") && !log.contains("Holon listening on"),
        "holon serve reported readiness or bound its listener"
    );
    let lower_log = log.to_ascii_lowercase();
    ensure!(
        !lower_log.contains("quarantin") && !log.contains("NoActiveDefaultAgent"),
        "shared corruption was reported as agent quarantine or default-agent unavailability"
    );
    ensure!(
        log.contains(db_path.to_string_lossy().as_ref())
            && lower_log.contains("database disk image is malformed"),
        "startup log did not identify shared runtime DB corruption: {log}"
    );
    match fs::read(home.join("run/quarantine-summary.json")) {
        Ok(bytes) => {
            let summary: serde_json::Value = serde_json::from_slice(&bytes)?;
            let current = &summary["current"];
            ensure!(
                summary["version"] == 2
                    && current["entries"].as_array().is_some_and(Vec::is_empty)
                    && current["omitted_entries"] == 0,
                "expected no quarantine entries in the v2 summary"
            );
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("reading quarantine summary"),
    }
    let db = rusqlite::Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let error = db
        .query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect_err("shared database corruption disappeared after holon serve exited");
    ensure!(
        matches!(&error, SqliteError::SqliteFailure(code, _) if code.code == ErrorCode::DatabaseCorrupt),
        "expected SQLite DatabaseCorrupt after holon serve exited, got {error}"
    );
    Ok(())
}

#[cfg(unix)]
fn spawn_offline_fixture_daemon(
    home: &std::path::Path,
    default_agent_id: &str,
    token: &str,
    provider_url: &str,
) -> Result<(tokio::process::Child, String, std::path::PathBuf)> {
    use std::{fs, process::Stdio};

    let address = prepare_offline_fixture_daemon(home, token)?;
    let log_path = home.join("serve.log");
    let log = fs::File::create(&log_path)?;
    let mut command = offline_fixture_daemon_command(home, default_agent_id, provider_url);
    command.arg("serve");
    add_offline_fixture_serve_args(&mut command, &address);
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?;
    Ok((child, address, log_path))
}

#[cfg(unix)]
fn prepare_offline_fixture_daemon(home: &std::path::Path, token: &str) -> Result<String> {
    use std::fs;

    fs::create_dir_all(home.join("ui"))?;
    fs::write(home.join("ui/index.html"), "offline-daemon-fixture")?;
    fs::write(home.join("control.token"), token)?;
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .to_string())
}

#[cfg(unix)]
fn offline_fixture_daemon_command(
    home: &std::path::Path,
    default_agent_id: &str,
    provider_url: &str,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon"));
    command
        .kill_on_drop(true)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .env("HOLON_WORKSPACE_DIR", home.join("workspace"))
        .env("HOLON_SOCKET_PATH", home.join("run/control.sock"))
        .env("HOLON_AGENT_ID", default_agent_id)
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env("OPENAI_API_KEY", "offline-fixture-key")
        .env("OPENAI_BASE_URL", provider_url)
        .env("RUST_LOG", "info")
        .current_dir(home);
    command
}

#[cfg(unix)]
fn add_offline_fixture_serve_args(command: &mut tokio::process::Command, address: &str) {
    command.args([
        "--listen",
        address,
        "--token-file",
        "control.token",
        "--web-dist",
        "ui",
        "--desktop-integration=false",
    ]);
}

#[cfg(unix)]
async fn stop_offline_fixture_daemon(
    home: &std::path::Path,
    default_agent_id: &str,
) -> Result<std::process::Output> {
    Ok(tokio::time::timeout(
        Duration::from_secs(20),
        offline_fixture_daemon_command(home, default_agent_id, OFFLINE_PROVIDER_URL)
            .args(["daemon", "stop", "--json"])
            .output(),
    )
    .await??)
}

#[cfg(unix)]
const OFFLINE_PROVIDER_URL: &str = "http://127.0.0.1:9";

#[cfg(unix)]
struct DiagnosticProvider {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl Drop for DiagnosticProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(unix)]
async fn start_diagnostic_provider() -> Result<DiagnosticProvider> {
    use axum::{extract::OriginalUri, http::StatusCode, routing::post, Json};
    use serde_json::{json, Value};

    let app = Router::new().route(
        "/{*path}",
        post(|OriginalUri(uri): OriginalUri, Json(body): Json<Value>| async move {
            if !uri.path().ends_with("/responses") {
                return Err(StatusCode::NOT_FOUND);
            }
            let request = body.to_string();
            let boot = if request.contains("diagnostic input boot two") {
                "two"
            } else if request.contains("diagnostic input boot one") {
                "one"
            } else {
                return Err(StatusCode::BAD_REQUEST);
            };
            Ok(Json(json!({
                "status": "completed",
                "usage": {"input_tokens": 3, "output_tokens": 1},
                "output": [{
                    "type": "message",
                    "content": [{"type": "output_text", "text": format!("diagnostic finished boot {boot}")}]
                }]
            })))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("diagnostic provider");
    });
    Ok(DiagnosticProvider { url, task })
}

#[cfg(unix)]
async fn complete_offline_diagnostic(
    client: &Client,
    base: &str,
    token: &str,
    agent_id: &str,
    boot: &str,
) -> Result<()> {
    use anyhow::ensure;
    use serde_json::{json, Value};

    let marker = format!("diagnostic finished boot {boot}");
    let receipt: Value = client
        .post(format!("{base}/api/control/agents/{agent_id}/prompt"))
        .bearer_auth(token)
        .json(&json!({"text": format!("diagnostic input boot {boot}")}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(
        receipt["message_id"].is_string(),
        "missing prompt receipt: {receipt}"
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let response = client
            .get(format!("{base}/api/agents/{agent_id}/briefs?limit=16"))
            .bearer_auth(token)
            .send()
            .await?;
        if response.status().is_success() && response.text().await?.contains(&marker) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "{agent_id} did not complete {receipt}"
        );
        sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(unix)]
async fn wait_for_offline_fixture_ready(
    child: &mut tokio::process::Child,
    client: &Client,
    address: &str,
) -> Result<()> {
    use anyhow::ensure;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        ensure!(
            child.try_wait()?.is_none(),
            "serve exited before reaching ready"
        );
        let response = client.get(format!("http://{address}/health")).send().await;
        if let Ok(response) = response.and_then(reqwest::Response::error_for_status) {
            if response.json::<serde_json::Value>().await?["startup"]["phase"] == "ready" {
                return Ok(());
            }
        }
        ensure!(
            Instant::now() < deadline,
            "daemon did not reach serving_ready"
        );
        sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(unix)]
const STATUS_BUSY_DEADLINE: Duration = Duration::from_secs(30);

#[cfg(unix)]
const CONTROL_STATUS_BUSY_RETRY: Duration = Duration::from_millis(100);

#[cfg(unix)]
fn is_transient_publication_busy(
    http_status: reqwest::StatusCode,
    body: &serde_json::Value,
) -> bool {
    // Readiness does not freeze the observer snapshot. Either the parent or a
    // child projection can advance while a status route is read.
    http_status == reqwest::StatusCode::SERVICE_UNAVAILABLE
        && body["code"] == "runtime_db_busy"
        && body["retryable"] == true
        && body["context"]["persistence_certainty"] == "definitely_not_committed"
        && matches!(
            body["context"]["operation"].as_str(),
            Some("observer publication" | "child observer publication")
        )
}

/// Retry predicate for the control-plane runtime status probe. `/api/control/
/// runtime/status` reads `public_agent_activity_snapshots()` and
/// `count_needs_attention()`, so the retryable busy signature is matched
/// without narrowing `context.operation`: the reader-pool and observer
/// publication paths can produce the same retryable 503 while the daemon is
/// still settling right after readiness.
///
/// Every other response, including a locked, quarantined, or unrelated 503,
/// must stay visible to the caller unchanged.
#[cfg(unix)]
fn is_transient_retryable_status_busy(
    http_status: reqwest::StatusCode,
    body: &serde_json::Value,
) -> bool {
    http_status == reqwest::StatusCode::SERVICE_UNAVAILABLE
        && body["code"] == "runtime_db_busy"
        && body["retryable"] == true
        && body["context"]["persistence_certainty"] == "definitely_not_committed"
}

/// Fetch a status document, retrying only the transient publication-busy
/// signature. Any other response is returned unchanged so the caller can
/// assert on its status and body.
#[cfg(unix)]
async fn request_status_retrying_transient_busy(
    client: &Client,
    url: &str,
    token: &str,
) -> Result<(reqwest::StatusCode, serde_json::Value)> {
    use anyhow::ensure;
    use serde_json::Value;

    let deadline = Instant::now() + STATUS_BUSY_DEADLINE;
    loop {
        let response = client.get(url).bearer_auth(token).send().await?;
        let http_status = response.status();
        let body: Value = response.json().await?;
        if !is_transient_publication_busy(http_status, &body) {
            return Ok((http_status, body));
        }
        ensure!(
            Instant::now() < deadline,
            "{url}: HTTP {http_status}: {body}"
        );
        sleep(Duration::from_millis(100)).await;
    }
}

/// Fetch the control-plane runtime status document with a bounded wall-clock
/// retry for the transient retryable busy signature.
///
/// Only `is_transient_retryable_status_busy` is retried. Any other response
/// (non-503, `runtime_db_locked`, `runtime_db_quarantined`, 400/401, ...) is
/// returned unchanged on the first attempt so the caller keeps its own
/// assertion. When the 30s `STATUS_BUSY_DEADLINE` budget is exhausted, the
/// final HTTP status and response body are preserved in the error and no
/// further attempt is made.
#[cfg(unix)]
async fn request_control_status_retrying_transient_busy(
    client: &Client,
    url: &str,
    token: &str,
) -> Result<(reqwest::StatusCode, serde_json::Value)> {
    use anyhow::ensure;
    use serde_json::Value;

    let deadline = Instant::now() + STATUS_BUSY_DEADLINE;
    loop {
        let response = client.get(url).bearer_auth(token).send().await?;
        let http_status = response.status();
        let body: Value = response.json().await?;
        if !is_transient_retryable_status_busy(http_status, &body) {
            return Ok((http_status, body));
        }
        // Serialize canonically (sorted keys) so the exhausted-budget error
        // carries a stable, comparable copy of the final response body.
        let canonical_body = serde_json::to_string(&body)?;
        ensure!(
            Instant::now() < deadline,
            "{url}: HTTP {http_status} persisted transient retryable status busy \
             after {STATUS_BUSY_DEADLINE:?}: {canonical_body}"
        );
        sleep(CONTROL_STATUS_BUSY_RETRY).await;
    }
}

/// Read the control-plane runtime status document, returning the final HTTP
/// status and body unchanged when the probe fails so callers can assert on
/// both fields.
#[cfg(unix)]
async fn read_control_runtime_status(
    client: &Client,
    url: &str,
    token: &str,
) -> Result<serde_json::Value> {
    let (http_status, body) =
        request_control_status_retrying_transient_busy(client, url, token).await?;
    let canonical_body = serde_json::to_string(&body)?;
    anyhow::ensure!(
        http_status.is_success(),
        "{url}: HTTP {http_status}: {canonical_body}"
    );
    Ok(body)
}

#[cfg(unix)]
async fn read_offline_fixture_status(
    client: &Client,
    url: &str,
    token: &str,
) -> Result<serde_json::Value> {
    use anyhow::ensure;

    let (http_status, body) = request_status_retrying_transient_busy(client, url, token).await?;
    ensure!(
        http_status.is_success(),
        "{url}: HTTP {http_status}: {body}"
    );
    Ok(body)
}

#[cfg(unix)]
pub async fn real_daemon_keeps_explicit_default_selection_across_restarts() -> Result<()> {
    use anyhow::{ensure, Context as _};
    use holon::types::AgentRegistryStatus;
    use serde_json::Value;

    const TOKEN: &str = "fixture-control-token";
    const A: &str = "selected-a";
    const B: &str = "default";
    let provider = start_diagnostic_provider().await?;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;

    for (a_status, has_b) in [
        (Some(AgentRegistryStatus::Active), true),
        (None, false),
        (None, true),
        (Some(AgentRegistryStatus::Deleted), false),
        (Some(AgentRegistryStatus::Deleted), true),
    ] {
        let home = tempdir()?;
        let path = home.path();
        let config = TestConfigBuilder::new()
            .with_data_dir(path.to_path_buf())
            .with_workspace_dir(path.join("workspace"))
            .with_control_token(TOKEN)
            .build_retained();
        let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("fixture")))?;
        let a_identity = if let Some(status) = a_status {
            host.create_public_named_agent(A, None, None, None).await?;
            let mut identity = host
                .runtime_db()
                .agent_identities()
                .latest(A)?
                .expect("seeded agent identity");
            identity.status = status;
            if status != AgentRegistryStatus::Active {
                host.runtime_db().agent_identities().upsert(&identity)?;
            }
            Some(identity)
        } else {
            None
        };
        if has_b {
            host.create_public_named_agent(B, None, None, None).await?;
        }
        let config = host.config();
        host.shutdown().await?;
        drop(host);

        for boot in 1..=2 {
            // The previous child is reaped before removing its fixture socket.
            let socket = path.join("run/control.sock");
            if socket.exists() {
                std::fs::remove_file(socket)?;
            }
            let (mut child, address, log) =
                spawn_offline_fixture_daemon(path, A, TOKEN, &provider.url)?;
            let check = async {
                wait_for_offline_fixture_ready(&mut child, &client, &address).await?;
                let base = format!("http://{address}");
                let status: Value = read_control_runtime_status(
                    &client,
                    &format!("{base}/api/control/runtime/status"),
                    TOKEN,
                )
                .await?;
                ensure!(status["healthy"] == true, "management not ready: {status}");
                let (default_status, default_body) = request_status_retrying_transient_busy(
                    &client,
                    &format!("{base}/api/status"),
                    TOKEN,
                )
                .await?;
                if a_status == Some(AgentRegistryStatus::Active) {
                    ensure!(
                        default_status.is_success(),
                        "{default_status} {default_body}"
                    );
                    let named = read_offline_fixture_status(
                        &client,
                        &format!("{base}/api/agents/{A}/status"),
                        TOKEN,
                    )
                    .await?;
                    ensure!(
                        default_body["identity"]["agent_id"] == named["identity"]["agent_id"]
                            && named["identity"]["agent_id"] == A,
                        "default and named requests must select A: {default_body} {named}"
                    );
                } else {
                    ensure!(
                        default_status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                            && default_body
                                .to_string()
                                .contains(&format!("configured default agent {A} is unavailable")),
                        "default request must fail against A: {default_status} {default_body}"
                    );
                }
                if has_b {
                    read_offline_fixture_status(
                        &client,
                        &format!("{base}/api/agents/{B}/status"),
                        TOKEN,
                    )
                    .await?;
                }
                let diagnostic_agent = if a_status == Some(AgentRegistryStatus::Active) {
                    Some(A)
                } else {
                    has_b.then_some(B)
                };
                if let Some(agent) = diagnostic_agent {
                    let boot_marker = if boot == 1 { "one" } else { "two" };
                    complete_offline_diagnostic(&client, &base, TOKEN, agent, boot_marker).await?;
                }
                client
                    .post(format!("{base}/api/control/runtime/shutdown"))
                    .bearer_auth(TOKEN)
                    .send()
                    .await?
                    .error_for_status()?;
                ensure!(tokio::time::timeout(Duration::from_secs(10), child.wait())
                    .await??
                    .success());
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if check.is_err() {
                let _ = child.kill().await;
            }
            check.with_context(|| {
                format!(
                    "A={a_status:?}, B={has_b}, boot={boot}\n{}",
                    std::fs::read_to_string(log).unwrap_or_default()
                )
            })?;
            let db = holon::runtime_db::RuntimeDb::open_and_migrate(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            let persisted = db.agent_identities().latest(A)?;
            ensure!(
                persisted
                    .as_ref()
                    .map(|record| (record.status, record.incarnation))
                    == a_identity
                        .as_ref()
                        .map(|record| (record.status, record.incarnation)),
                "startup created or changed the selected identity"
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
async fn offline_daemon_sample(isolated: &str, has_peer: bool) -> Result<()> {
    use anyhow::{ensure, Context as _};
    use holon::types::TurnTriggerSummary;
    use serde_json::{json, Value};
    use std::fs;

    const TOKEN: &str = "fixture-control-token";
    const PEER: &str = "healthy-peer";

    let home = tempdir()?;
    let home = home.path();
    let workspace = home.join("workspace");
    let config = TestConfigBuilder::new()
        .with_data_dir(home.to_path_buf())
        .with_workspace_dir(workspace.clone())
        .with_control_token(TOKEN)
        .build_retained();
    let db_path = config.runtime_db_path();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;

    // Seed on the current schema. Corruption must happen after migration
    // and after all seed writers have shut down.
    let (host, base, server) = spawn_server_with_config(config).await?;
    let active_agents: Vec<_> = has_peer
        .then_some(PEER)
        .into_iter()
        .chain(std::iter::once(isolated))
        .collect();
    for agent_id in active_agents.iter().copied().filter(|id| *id != "default") {
        client
            .post(format!("{base}/api/control/agents/{agent_id}/create"))
            .bearer_auth(TOKEN)
            .json(&json!({}))
            .send()
            .await?
            .error_for_status()?;
    }
    // Both owners must be recovered during startup, not activated on demand
    // by the later status probes. Neither timer can fire during the test.
    for &agent_id in &active_agents {
        client
            .post(format!("{base}/api/control/agents/{agent_id}/timers"))
            .bearer_auth(TOKEN)
            .json(&json!({"instruction": "startup fixture", "duration_ms": 3_600_000}))
            .send()
            .await?
            .error_for_status()?;
    }
    let runtime = host.get_or_create_agent(isolated).await?;
    // This historical input is strict, but never owned an execution binding
    // or a pending task. Removing a current binding source would instead fail
    // the pre-server storage gate, which must not be isolated.
    let source = runtime
        .storage()
        .commit_message_evidence(&MessageEnvelope::new(
            isolated,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "historical strict input".into(),
            },
        ))?;
    const TURN_ID: &str = "turn-offline-strict-reference";
    let mut turn = TurnRecord::new(isolated, TURN_ID, 1);
    turn.trigger = Some(TurnTriggerSummary::from_message(&source));
    turn.input_message_ids = vec![source.id.clone()];
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 1,
    });
    runtime.storage().commit_turn_record(&turn)?;
    let message_id = source.id;
    server.abort();
    host.shutdown().await?;
    drop(runtime);
    drop(host);
    {
        let mut db = rusqlite::Connection::open(db_path)?;
        let tx = db.transaction()?;
        let incarnation: u64 = tx.query_row(
            "SELECT identity_incarnation FROM agent_episode_continuity WHERE agent_id = ?1",
            [isolated],
            |row| row.get(0),
        )?;
        // The raw writers do not register InputEvidence. Give these two
        // fixture records their initial canonical revisions without creating
        // an execution attempt or changing the daemon's startup gates.
        ensure!(
            tx.execute(
                "UPDATE turn_records SET identity_incarnation = ?3, input_evidence_revision = 1
             WHERE agent_id = ?1 AND turn_id = ?2 AND input_evidence_revision IS NULL",
                rusqlite::params![isolated, TURN_ID, incarnation],
            )? == 1,
            "fixture turn was not registered"
        );
        ensure!(
            tx.execute(
                "UPDATE messages SET identity_incarnation = ?3, input_evidence_revision = 1
             WHERE agent_id = ?1 AND evidence_id = ?2 AND input_evidence_revision IS NULL",
                rusqlite::params![isolated, message_id, incarnation],
            )? == 1,
            "fixture message was not registered"
        );
        let deleted = tx.execute(
            "DELETE FROM messages WHERE agent_id = ?1 AND evidence_id = ?2
             AND identity_incarnation = ?3 AND input_evidence_revision = 1
             AND NOT EXISTS (SELECT 1 FROM input_evidence_prune_tombstones e
                 WHERE e.agent_id = messages.agent_id
                   AND e.identity_incarnation = messages.identity_incarnation
                   AND e.family = 'message' AND e.record_id = messages.evidence_id)",
            rusqlite::params![isolated, message_id, incarnation],
        )?;
        ensure!(
            deleted == 1,
            "fixture did not remove canonical input {message_id}"
        );
        tx.commit()?;
    }

    let provider = if has_peer {
        Some(start_diagnostic_provider().await?)
    } else {
        None
    };
    let provider_url = provider
        .as_ref()
        .map_or(OFFLINE_PROVIDER_URL, |provider| provider.url.as_str());
    for boot in ["one", "two"] {
        let socket = home.join("run/control.sock");
        if socket.exists() {
            fs::remove_file(socket)?;
        }
        let (mut child, address, log_path) =
            spawn_offline_fixture_daemon(home, "default", TOKEN, provider_url)?;
        let check = async {
            wait_for_offline_fixture_ready(&mut child, &client, &address).await?;
            let status = read_offline_fixture_status(
                &client,
                &format!("http://{address}/api/control/runtime/status"),
                TOKEN,
            )
            .await?;
            ensure!(
                status["healthy"] == true,
                "daemon must stay healthy: {status}"
            );
            let activity = &status["activity"];
            let live = &activity["quarantined_agents"];
            let expected = json!([{
                "agent_id": isolated,
                "stage": "storage_constructor",
                "reason": "bootstrap_state_inconsistent",
                "detail_code": "input_evidence_reference_missing"
            }]);
            ensure!(
                *live == expected,
                "unexpected quarantine activity: {activity}"
            );
            ensure!(
                activity["quarantined_agent_count"] == 1
                    && activity["quarantined_agents_omitted"] == 0,
                "quarantine count and list diverged: {activity}"
            );

            let summary: Value =
                serde_json::from_slice(&fs::read(home.join("run/quarantine-summary.json"))?)?;
            let current = &summary["current"];
            let entries = current["entries"]
                .as_array()
                .context("missing current quarantine entries")?;
            ensure!(
                summary["version"] == 2 && entries.len() == 1 && current["omitted_entries"] == 0,
                "unexpected quarantine summary: {summary}"
            );
            for field in ["agent_id", "stage", "reason", "detail_code"] {
                ensure!(
                    entries[0][field] == live[0][field],
                    "summary and status differ on {field}"
                );
            }
            let (default_status, default_body) = request_status_retrying_transient_busy(
                &client,
                &format!("http://{address}/api/status"),
                TOKEN,
            )
            .await?;
            if isolated == "default" {
                ensure!(
                    default_status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                        && default_body
                            .to_string()
                            .contains("configured default agent default is unavailable"),
                    "default request must fail against the configured identity: \
                     {default_status} {default_body}"
                );
            } else {
                ensure!(
                    default_status.is_success(),
                    "{default_status} {default_body}"
                );
            }
            for healthy in has_peer
                .then_some(PEER)
                .into_iter()
                .chain(std::iter::once("default"))
                .filter(|agent| *agent != isolated)
            {
                read_offline_fixture_status(
                    &client,
                    &format!("http://{address}/api/agents/{healthy}/status"),
                    TOKEN,
                )
                .await
                .with_context(|| format!("healthy agent {healthy} must serve after recovery"))?;
            }
            if has_peer {
                complete_offline_diagnostic(
                    &client,
                    &format!("http://{address}"),
                    TOKEN,
                    PEER,
                    boot,
                )
                .await?;
            }
            let log = fs::read_to_string(&log_path)?;
            let default_warning = log.lines().any(|line| {
                line.contains("NoActiveDefaultAgent")
                    && line.contains("startup_id=")
                    && line.contains("default")
            });
            ensure!(
                default_warning == (isolated == "default"),
                "unexpected default agent warning"
            );
            shutdown_offline_fixture_daemon(
                &client,
                &address,
                TOKEN,
                boot,
                &mut child,
                OFFLINE_FIXTURE_SHUTDOWN_EXIT_TIMEOUT,
            )
            .await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if check.is_err() {
            let _ = child.kill().await;
        }
        check.with_context(|| {
            format!(
                "isolated={isolated} peer={has_peer} boot={boot}\n{}",
                fs::read_to_string(&log_path).unwrap_or_default()
            )
        })?;
    }
    Ok(())
}

#[cfg(unix)]
const OFFLINE_FIXTURE_SHUTDOWN_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Send one shutdown request using the caller's client deadline (no retry, no
/// sleep), verify the complete HTTP 2xx JSON receipt (`ok=true` and
/// `shutdown_requested=true`), and then independently wait for the daemon
/// child to exit with status 0 within `exit_timeout`.
///
/// The response body is read before checking the HTTP status so failure
/// diagnostics distinguish four stages: incomplete request/body, HTTP status
/// error, malformed or negative receipt, and child exit failure (timeout or
/// non-zero exit). Killing a timed-out child is cleanup only and never turns a
/// timeout into success.
#[cfg(unix)]
async fn shutdown_offline_fixture_daemon(
    client: &Client,
    address: &str,
    token: &str,
    boot: &str,
    child: &mut tokio::process::Child,
    exit_timeout: Duration,
) -> Result<()> {
    use anyhow::{ensure, Context as _};
    use serde_json::Value;

    let response = client
        .post(format!("http://{address}/api/control/runtime/shutdown"))
        .bearer_auth(token)
        .send()
        .await
        .with_context(|| format!("shutdown request did not complete (boot {boot})"))?;
    let receipt_status = response.status();
    let receipt_body = response.text().await.with_context(|| {
        format!("shutdown response body did not complete (boot {boot}, status {receipt_status})")
    })?;
    ensure!(
        receipt_status.is_success(),
        "shutdown receipt status error (boot {boot}): {receipt_status}: {receipt_body}"
    );
    let receipt: Value = serde_json::from_str(&receipt_body)
        .with_context(|| format!("shutdown receipt JSON invalid (boot {boot}): {receipt_body}"))?;
    ensure!(
        receipt["ok"] == true && receipt["shutdown_requested"] == true,
        "shutdown receipt incomplete or negative (boot {boot}): {receipt}"
    );
    let exit_status = match tokio::time::timeout(exit_timeout, child.wait()).await {
        Ok(waited) => waited
            .with_context(|| format!("waiting for shutdown child exit failed (boot {boot})"))?,
        Err(_) => {
            let _ = child.kill().await;
            anyhow::bail!(
                "shutdown child exit timed out after {:?} (boot {boot})",
                exit_timeout
            );
        }
    };
    ensure!(
        exit_status.success(),
        "shutdown child exited with non-zero status (boot {boot}): {exit_status}"
    );
    Ok(())
}

#[cfg(unix)]
async fn spawn_exited_stub_child(exit_code: i32) -> Result<tokio::process::Child> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt as _;

    let mut child = tokio::process::Command::new("/bin/sh")
        .args(["-c", &format!("exit {exit_code}")])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // Draining piped stdout to EOF guarantees the process has finished and
    // closed its descriptor without reaping `child` before the helper runs.
    let mut stdout = child.stdout.take().expect("piped stub child stdout");
    let mut sink = Vec::new();
    stdout.read_to_end(&mut sink).await?;
    Ok(child)
}

#[cfg(unix)]
fn spawn_hanging_stub_child() -> Result<tokio::process::Child> {
    use std::process::Stdio;

    Ok(tokio::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 30"])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?)
}

#[cfg(unix)]
async fn start_shutdown_stub_server(
    status: axum::http::StatusCode,
    body: &'static str,
    expected_token: &'static str,
) -> Result<(
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
)> {
    use axum::{http::HeaderMap, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let route_hits = hits.clone();
    let app = Router::new().route(
        "/api/control/runtime/shutdown",
        post(move |headers: HeaderMap| {
            let route_hits = route_hits.clone();
            async move {
                route_hits.fetch_add(1, Ordering::SeqCst);
                let expected = format!("Bearer {expected_token}");
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok());
                assert_eq!(auth, Some(expected.as_str()));
                (status, body)
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("shutdown stub server");
    });
    Ok((address, hits, server))
}

#[cfg(unix)]
pub async fn offline_daemon_shutdown_rejects_no_response_even_when_child_exits_zero() -> Result<()>
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    const TOKEN: &str = "fixture-control-token";
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(200))
        .build()?;

    // Subcase 1: connection closed with no response while child already exited 0.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.to_string();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                server_hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0_u8; 256];
                let _ = stream.read(&mut buf).await;
                drop(stream);
            }
        });
        let mut child = spawn_exited_stub_child(0).await?;
        let err = shutdown_offline_fixture_daemon(
            &client,
            &address,
            TOKEN,
            "one",
            &mut child,
            Duration::from_secs(1),
        )
        .await
        .expect_err("EOF without shutdown response must fail even if child exited 0");
        let message = format!("{err:#}");
        assert!(
            message.contains("shutdown request did not complete (boot one)"),
            "expected incomplete-request error, got: {message}"
        );
        assert!(child.wait().await?.success());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    // Subcase 2: stalled connection times out past client deadline while child already exited 0.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.to_string();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            if let Ok((_stream, _)) = listener.accept().await {
                server_hits.fetch_add(1, Ordering::SeqCst);
                let _ = release_rx.await;
            }
        });
        let mut child = spawn_exited_stub_child(0).await?;
        let err = shutdown_offline_fixture_daemon(
            &client,
            &address,
            TOKEN,
            "two",
            &mut child,
            Duration::from_secs(1),
        )
        .await
        .expect_err("timed-out shutdown request must fail even if child exited 0");
        let message = format!("{err:#}");
        assert!(
            message.contains("shutdown request did not complete (boot two)")
                && message.to_ascii_lowercase().contains("timed out"),
            "expected request-timeout error, got: {message}"
        );
        assert!(child.wait().await?.success());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let _ = release_tx.send(());
        server.abort();
    }

    // Subcase 3: headers sent, body truncated mid-stream while child already exited 0.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.to_string();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                server_hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0_u8; 512];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\n\r\n{\"ok\":true")
                    .await;
                let _ = stream.shutdown().await;
            }
        });
        let mut child = spawn_exited_stub_child(0).await?;
        let err = shutdown_offline_fixture_daemon(
            &client,
            &address,
            TOKEN,
            "two",
            &mut child,
            Duration::from_secs(1),
        )
        .await
        .expect_err("truncated response body must fail even if child exited 0");
        let message = format!("{err:#}");
        assert!(
            message.contains("shutdown response body did not complete (boot two"),
            "expected incomplete-body error, got: {message}"
        );
        assert!(child.wait().await?.success());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    Ok(())
}

#[cfg(unix)]
pub async fn offline_daemon_shutdown_rejects_error_http_status() -> Result<()> {
    use axum::http::StatusCode;
    use std::sync::atomic::Ordering;

    const TOKEN: &str = "fixture-control-token";
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;

    for (case, status, body) in [
        (
            "json-error-body",
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"ok":false,"error":"shutdown failed"}"#,
        ),
        (
            "json-positive-body-on-500",
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"ok":true,"shutdown_requested":true}"#,
        ),
        (
            "plain-text-500",
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal server error",
        ),
    ] {
        let (address, hits, server) = start_shutdown_stub_server(status, body, TOKEN).await?;
        let mut child = spawn_exited_stub_child(0).await?;
        let err = shutdown_offline_fixture_daemon(
            &client,
            &address,
            TOKEN,
            "one",
            &mut child,
            Duration::from_secs(1),
        )
        .await
        .expect_err(&format!("{case}: non-2xx shutdown status must fail"));
        let message = format!("{err:#}");
        assert!(
            message.contains("shutdown receipt status error (boot one): 500")
                && message.contains(body)
                && !message.contains("JSON invalid"),
            "{case}: expected status error carrying raw body, got: {message}"
        );
        assert!(child.wait().await?.success());
        assert_eq!(hits.load(Ordering::SeqCst), 1, "{case}");
        server.abort();
    }

    Ok(())
}

#[cfg(unix)]
pub async fn offline_daemon_shutdown_rejects_malformed_or_negative_receipt() -> Result<()> {
    use axum::http::StatusCode;
    use std::sync::atomic::Ordering;

    const TOKEN: &str = "fixture-control-token";
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;

    for (case, body, expected_stage) in [
        (
            "truncated-json",
            "{truncated",
            "shutdown receipt JSON invalid",
        ),
        ("empty-body", "", "shutdown receipt JSON invalid"),
        (
            "ok-false",
            r#"{"ok":false,"shutdown_requested":true}"#,
            "shutdown receipt incomplete or negative",
        ),
        (
            "missing-shutdown-requested",
            r#"{"ok":true}"#,
            "shutdown receipt incomplete or negative",
        ),
        (
            "shutdown-requested-false",
            r#"{"ok":true,"shutdown_requested":false}"#,
            "shutdown receipt incomplete or negative",
        ),
        (
            "missing-ok",
            r#"{"shutdown_requested":true}"#,
            "shutdown receipt incomplete or negative",
        ),
    ] {
        let (address, hits, server) =
            start_shutdown_stub_server(StatusCode::OK, body, TOKEN).await?;
        let mut child = spawn_exited_stub_child(0).await?;
        let err = shutdown_offline_fixture_daemon(
            &client,
            &address,
            TOKEN,
            "two",
            &mut child,
            Duration::from_secs(1),
        )
        .await
        .expect_err(&format!("{case}: bad shutdown receipt must fail"));
        let message = format!("{err:#}");
        assert!(
            message.contains(expected_stage),
            "{case}: expected {expected_stage:?}, got: {message}"
        );
        assert!(child.wait().await?.success());
        assert_eq!(hits.load(Ordering::SeqCst), 1, "{case}");
        server.abort();
    }

    Ok(())
}

#[cfg(unix)]
pub async fn offline_daemon_shutdown_rejects_child_exit_timeout_and_nonzero_exit() -> Result<()> {
    use axum::http::StatusCode;
    use std::sync::atomic::Ordering;

    const TOKEN: &str = "fixture-control-token";
    const VALID_RECEIPT: &str = r#"{"ok":true,"shutdown_requested":true}"#;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;

    // Subcase 1: valid receipt followed by non-zero child exit fails immediately
    // without waiting for the 10s exit deadline.
    {
        let (address, hits, server) =
            start_shutdown_stub_server(StatusCode::OK, VALID_RECEIPT, TOKEN).await?;
        let mut child = spawn_exited_stub_child(7).await?;
        let started = Instant::now();
        let err = shutdown_offline_fixture_daemon(
            &client,
            &address,
            TOKEN,
            "one",
            &mut child,
            OFFLINE_FIXTURE_SHUTDOWN_EXIT_TIMEOUT,
        )
        .await
        .expect_err("non-zero child exit after shutdown receipt must fail");
        let elapsed = started.elapsed();
        let message = format!("{err:#}");
        assert!(
            message.contains("shutdown child exited with non-zero status (boot one)")
                && message.contains('7'),
            "expected non-zero exit error, got: {message}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "non-zero exit should fail immediately rather than waiting for 10s timeout (took {elapsed:?})"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    // Subcase 2: valid receipt followed by child hanging past exit timeout fails;
    // the post-timeout kill cleans up the child without masking the failure.
    {
        let (address, hits, server) =
            start_shutdown_stub_server(StatusCode::OK, VALID_RECEIPT, TOKEN).await?;
        let mut child = spawn_hanging_stub_child()?;
        let err = shutdown_offline_fixture_daemon(
            &client,
            &address,
            TOKEN,
            "two",
            &mut child,
            Duration::from_millis(200),
        )
        .await
        .expect_err("hanging child past shutdown exit timeout must fail");
        let message = format!("{err:#}");
        assert!(
            message.contains("shutdown child exit timed out"),
            "expected child-exit-timeout error, got: {message}"
        );
        assert!(
            child.try_wait()?.is_some(),
            "timed-out child should have been killed and reaped for cleanup"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    Ok(())
}

#[cfg(unix)]
async fn start_request_status_stub_server(
    responses: Vec<(axum::http::StatusCode, &'static str)>,
    expected_token: &'static str,
) -> Result<(
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
)> {
    use axum::{http::HeaderMap, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let route_hits = hits.clone();
    let responses = Arc::new(responses);
    let app = Router::new().route(
        "/api/control/runtime/status",
        get(move |headers: HeaderMap| {
            let route_hits = route_hits.clone();
            let responses = responses.clone();
            async move {
                let index = route_hits.fetch_add(1, Ordering::SeqCst);
                let expected = format!("Bearer {expected_token}");
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok());
                assert_eq!(auth, Some(expected.as_str()));
                let (status, body) = responses
                    .get(index)
                    .copied()
                    .unwrap_or_else(|| *responses.last().expect("at least one response"));
                (status, body)
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("runtime status stub server");
    });
    Ok((address, hits, server))
}

/// Focused fixture for the bounded retry added to the
/// `/api/control/runtime/status` probe in
/// `real_daemon_keeps_explicit_default_selection_across_restarts` (#5531).
///
/// It pins the three paths the probe must support: a transient retryable 503
/// that resolves to success, a persistent retryable 503 that exhausts the
/// wall-clock budget while keeping the final status and body, and a
/// non-retryable response that must fail immediately without another attempt.
#[cfg(unix)]
pub async fn control_runtime_status_probe_retries_transient_busy_only() -> Result<()> {
    use axum::http::StatusCode;
    use serde_json::Value;
    use std::sync::atomic::Ordering;

    const TOKEN: &str = "fixture-control-token";
    const BUSY_BODY: &str = r#"{"code":"runtime_db_busy","retryable":true,"context":{"persistence_certainty":"definitely_not_committed","operation":"unknown"}}"#;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;

    // Subcase 1: a transient retryable 503 resolves to a healthy status, and
    // the probe still returns the body for the caller's `healthy` assertion.
    {
        let (address, hits, server) = start_request_status_stub_server(
            vec![
                (StatusCode::SERVICE_UNAVAILABLE, BUSY_BODY),
                (StatusCode::OK, r#"{"healthy":true}"#),
            ],
            TOKEN,
        )
        .await?;
        let body = read_control_runtime_status(
            &client,
            &format!("http://{address}/api/control/runtime/status"),
            TOKEN,
        )
        .await?;
        assert_eq!(body["healthy"], true);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.abort();
    }

    // Subcase 2: a persistent retryable 503 exhausts the budget; the error
    // keeps the final HTTP status and response body, and no attempt is made
    // once the 30s wall-clock deadline has passed.
    {
        let (address, hits, server) = start_request_status_stub_server(
            vec![(StatusCode::SERVICE_UNAVAILABLE, BUSY_BODY)],
            TOKEN,
        )
        .await?;
        let started = Instant::now();
        let err = read_control_runtime_status(
            &client,
            &format!("http://{address}/api/control/runtime/status"),
            TOKEN,
        )
        .await
        .expect_err("persistent retryable busy must exhaust the budget");
        let elapsed = started.elapsed();
        let message = format!("{err:#}");
        let busy: Value = serde_json::from_str(BUSY_BODY)?;
        let expected_body = serde_json::to_string(&busy)?;
        assert!(
            message.contains("HTTP 503") && message.contains(&expected_body),
            "exhausted budget error must keep final status and body, got: {message}"
        );
        assert!(
            elapsed >= STATUS_BUSY_DEADLINE
                && elapsed < STATUS_BUSY_DEADLINE + Duration::from_secs(5),
            "retry budget should run to the 30s wall-clock deadline, took {elapsed:?}"
        );
        let attempts = hits.load(Ordering::SeqCst);
        assert!(
            attempts >= 2 && attempts <= 400,
            "expected bounded retries within the deadline, got {attempts} attempts"
        );
        server.abort();
    }

    // Subcase 3: a non-retryable response (400, or a locked/quarantined 503)
    // is returned unchanged after one attempt so the caller can assert on it.
    for (case, status, body) in [
        (
            "bad-request",
            StatusCode::BAD_REQUEST,
            r#"{"code":"request_body_rejected"}"#,
        ),
        (
            "runtime-db-locked",
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"code":"runtime_db_locked","retryable":false,"context":{"persistence_certainty":"unknown"}}"#,
        ),
        (
            "runtime-db-quarantined",
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"code":"runtime_db_quarantined","retryable":false,"context":{"persistence_certainty":"unknown"}}"#,
        ),
    ] {
        let (address, hits, server) =
            start_request_status_stub_server(vec![(status, body)], TOKEN).await?;
        let err = read_control_runtime_status(
            &client,
            &format!("http://{address}/api/control/runtime/status"),
            TOKEN,
        )
        .await
        .expect_err(&format!(
            "{case}: non-retryable response must fail the probe"
        ));
        let message = format!("{err:#}");
        let expected_body = serde_json::to_string(&serde_json::from_str::<Value>(body)?)?;
        assert!(
            message.contains(&format!("HTTP {status}")) && message.contains(&expected_body),
            "{case}: expected final status and body in error, got: {message}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "{case}: non-retryable response must not be retried"
        );
        server.abort();
    }

    Ok(())
}
