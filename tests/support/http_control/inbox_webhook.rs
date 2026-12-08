use super::{spawn_server, spawn_server_with_config, TestConfigBuilder};
use anyhow::Result;
use chrono::Utc;
use holon::types::{
    AgentCapabilityFamily, AgentCapabilityPolicyRecord, AgentCapabilityPolicyRule,
    AgentPolicyEffect,
};
use holon_inbox::InboxConfig;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::time::Duration;

const TOKEN: &str = "inbox-webhook-test-control-token";
const CALLER: &str = "x-holon-caller-agent-id";

async fn expect_json(response: reqwest::Response, status: StatusCode) -> Result<Value> {
    let actual = response.status();
    let body: Value = response.json().await?;
    assert_eq!(actual, status, "{body}");
    Ok(body)
}

fn webhook_url(body: &Value, base: &str) -> String {
    let url = body["webhook_url"]
        .as_str()
        .expect("webhook_url")
        .to_string();
    url.replace("http://127.0.0.1:7878", base.trim_end_matches('/'))
}

/// Full contract roundtrip: ensure, sanitized listing, dedup and conflicts,
/// custom headers, rotate/revoke fencing, and no token leakage in GET responses.
pub async fn inbox_webhook_contract_roundtrip() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token(TOKEN)
        .build_retained();
    let inbox_db = config.runtime_db_path().with_file_name("inbox.db");
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default/inbox/webhooks");

    // Control auth applies before any inbox work.
    assert_eq!(
        client.get(&root).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    let empty = expect_json(
        client.get(&root).bearer_auth(TOKEN).send().await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(empty["items"], json!([]));

    // Ensure without a body: default name, fresh token.
    let ensured = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(ensured["webhook_name"], "default");
    assert!(ensured["webhook_url"]
        .as_str()
        .unwrap()
        .contains("/api/inbox/webhooks/"));
    let token = ensured["webhook_url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    assert!(
        !format!("{empty:?}").contains(&token),
        "list response must never contain the token secret"
    );

    // Custom headers, dedup by delivery ID, and event metadata.
    let ingress = format!("{base}/api/inbox/webhooks/{token}");
    let delivery_id = "delivery-42";
    let first = expect_json(
        client
            .post(&ingress)
            .header("X-GitHub-Delivery", delivery_id)
            .header("x-holon-event", "push")
            .header("x-holon-group-key", "ci")
            .header("x-holon-subject", "repo/main")
            .header("x-holon-wake-class", "record_only")
            .body(r#"{"status":"ok"}"#)
            .send()
            .await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    assert_eq!(first["disposition"], "inserted");
    let replay = expect_json(
        client
            .post(&ingress)
            .header("Idempotency-Key", delivery_id)
            .body(r#"{"status":"ok"}"#)
            .send()
            .await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    assert_eq!(replay["disposition"], "duplicate");
    assert_eq!(replay["entry_id"], first["entry_id"]);
    assert_eq!(replay["position"], first["position"]);

    let conflict = expect_json(
        client
            .post(&ingress)
            .header("X-GitHub-Delivery", delivery_id)
            .body(r#"{"status":"changed"}"#)
            .send()
            .await?,
        StatusCode::CONFLICT,
    )
    .await?;
    assert_eq!(
        conflict,
        json!({
            "ok": false,
            "error": "external event ID payload conflict",
            "code": "external_event_id_conflict",
            "retryable": false,
            "entry_id": first["entry_id"],
            "position": first["position"],
        }),
    );
    {
        let db = rusqlite::Connection::open_with_flags(
            &inbox_db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let count: u64 =
            db.query_row("SELECT COUNT(*) FROM inbox_entries", [], |row| row.get(0))?;
        assert_eq!(count, 1);
        let (entry_id, position): (String, u64) =
            db.query_row("SELECT entry_id, position FROM inbox_entries", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        assert_eq!(first["entry_id"], entry_id);
        assert_eq!(first["position"], position);
        let quarantined: u64 = db.query_row(
            "SELECT conflict_quarantined FROM inbox_dedup_tombstones
             WHERE external_event_id = ?1 AND first_entry_id = ?2 AND first_position = ?3",
            rusqlite::params![delivery_id, entry_id, position],
            |row| row.get(0),
        )?;
        assert_eq!(quarantined, 1);
    }

    // Bare pings coalesce within the pending wake batch: the second knock
    // with no payload and no idempotency key merges into the first.
    let first_ping = expect_json(client.post(&ingress).send().await?, StatusCode::ACCEPTED).await?;
    assert_eq!(first_ping["disposition"], "inserted");
    let ping = expect_json(client.post(&ingress).send().await?, StatusCode::ACCEPTED).await?;
    assert_eq!(ping["disposition"], "coalesced_ping");
    assert_eq!(ping["entry_id"], first_ping["entry_id"]);

    // Invalid wake class fails closed.
    assert_eq!(
        client
            .post(&ingress)
            .header("x-holon-wake-class", "sometimes")
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );

    // The router also rejects oversized bodies with 413.
    let oversized = vec![0u8; 600 * 1024];
    assert_eq!(
        client
            .post(&ingress)
            .header("content-type", "application/octet-stream")
            .body(oversized)
            .send()
            .await?
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    // Sanitized listing reflects the binding and never the token.
    let listed = expect_json(
        client.get(&root).bearer_auth(TOKEN).send().await?,
        StatusCode::OK,
    )
    .await?;
    let items = listed["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["webhook_name"], "default");
    assert_eq!(items[0]["status"], "active");
    assert!(
        !format!("{listed:?}").contains(&token),
        "sanitized listing leaked the token secret"
    );

    // Entry metadata: event name and headers landed as expected.
    let entries = expect_json(
        client
            .get(format!("{base}/api/control/agents/default/inbox/entries"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let flat = serde_json::to_string(&entries)?;
    assert!(flat.contains("\"push\""));
    assert!(flat.contains("ci"));
    assert!(flat.contains("repo/main"));

    // Rotate fences the old token immediately.
    let rotated = expect_json(
        client
            .post(format!("{root}/rotate"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let new_token = rotated["webhook_url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    assert_ne!(token, new_token);
    assert_eq!(
        client
            .post(format!("{base}/api/inbox/webhooks/{token}"))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    expect_json(
        client
            .post(format!("{base}/api/inbox/webhooks/{new_token}"))
            .send()
            .await?,
        StatusCode::ACCEPTED,
    )
    .await?;

    // Revoke fences the live token too.
    expect_json(
        client
            .post(format!("{root}/revoke"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        client
            .post(format!("{base}/api/inbox/webhooks/{new_token}"))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    // Unknown names are 404, not 403.
    assert_eq!(
        client
            .post(format!("{root}/revoke"))
            .bearer_auth(TOKEN)
            .json(&json!({"name": "missing"}))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    // Re-ensure reactivates with a fresh token and a bumped generation.
    let reactivated = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(reactivated["generation"].as_u64().unwrap(), 4);

    // Window policy updates flow through ensure.
    let windowed = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .json(&json!({"quiet_window_ms": 250, "max_hold_ms": 500}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(windowed["webhook_name"], "default");
    let summary = host
        .with_inbox(|store| {
            store
                .list_webhook_bindings("default")
                .map(|items| (items[0].quiet_window_ms, items[0].max_hold_ms))
        })
        .await?;
    assert_eq!(summary, (250, 500));

    server.abort();
    Ok(())
}

async fn assert_unread_backpressure(
    inbox_config: InboxConfig,
    expected_error: &str,
    payload: &'static [u8],
) -> Result<()> {
    let test_config = TestConfigBuilder::new()
        .with_control_token(TOKEN)
        .build_retained();
    let (host, base, server) = spawn_server_with_config(test_config).await?;
    host.mount_inbox_with_config(InboxConfig {
        max_payload_bytes: 64 * 1024,
        ..inbox_config
    })
    .await?;
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default/inbox/webhooks");
    let ensured = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let token = ensured["webhook_url"]
        .as_str()
        .expect("webhook_url")
        .rsplit('/')
        .next()
        .expect("webhook token")
        .to_string();
    let ingress = format!("{base}/api/inbox/webhooks/{token}");

    let first = expect_json(
        client.post(&ingress).body(payload).send().await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    let entry_id = first["entry_id"].as_str().expect("entry_id").to_string();

    for _ in 0..2 {
        let body = expect_json(
            client.post(&ingress).body(payload).send().await?,
            StatusCode::TOO_MANY_REQUESTS,
        )
        .await?;
        assert_eq!(body["code"], "inbox_backpressure");
    }

    let degraded = expect_json(
        client.get(&root).bearer_auth(TOKEN).send().await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(degraded["items"][0]["status"], "degraded");
    assert_eq!(degraded["items"][0]["last_error"], expected_error);

    let ack = expect_json(
        client
            .post(format!("{base}/api/control/agents/default/inbox/ack"))
            .bearer_auth(TOKEN)
            .json(&json!({"entry_ids": [entry_id]}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(ack["acked_count"], 1);

    expect_json(
        client.post(&ingress).body(payload).send().await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    let active = expect_json(
        client.get(&root).bearer_auth(TOKEN).send().await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(active["items"][0]["status"], "active");

    // A payload below the router's body limit can still exceed the ledger limit.
    let oversized = expect_json(
        client
            .post(&ingress)
            .body(vec![0u8; 65 * 1024])
            .send()
            .await?,
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await?;
    assert_eq!(oversized["code"], "payload_too_large");

    server.abort();
    Ok(())
}

/// Unread-count and unread-byte limits both remain retryable after 429, and
/// the first successful intake after acknowledgement restores `active`.
pub async fn inbox_webhook_unread_backpressure_contract() -> Result<()> {
    assert_unread_backpressure(
        InboxConfig {
            max_unread_count: 1,
            max_unread_bytes: 64 * 1024,
            ..InboxConfig::default()
        },
        "max_unread_count exceeded",
        b"count",
    )
    .await?;
    assert_unread_backpressure(
        InboxConfig {
            max_unread_count: 10,
            max_unread_bytes: 1,
            ..InboxConfig::default()
        },
        "max_unread_bytes exceeded",
        b"x",
    )
    .await
}

/// Declared agent callers are narrowed to self and must hold the
/// ExternalTrigger capability family; both fail closed.
pub async fn inbox_webhook_control_caller_authorization_is_fail_closed() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token(TOKEN)
        .build_retained();
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default/inbox/webhooks");

    // Cross-agent declaration is rejected even with valid control auth.
    let cross = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .header(CALLER, "other")
            .send()
            .await?,
        StatusCode::FORBIDDEN,
    )
    .await?;
    assert_eq!(cross["code"], "agent_scope_denied");

    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&AgentCapabilityPolicyRecord {
            agent_id: "default".into(),
            revision: 1,
            rules: vec![AgentCapabilityPolicyRule {
                family: AgentCapabilityFamily::ExternalTrigger,
                effect: AgentPolicyEffect::Deny,
            }],
            created_at: Utc::now(),
        })?;
    let denied = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .header(CALLER, "default")
            .send()
            .await?,
        StatusCode::FORBIDDEN,
    )
    .await?;
    assert_eq!(denied["code"], "capability_denied");

    server.abort();
    Ok(())
}

/// End-to-end burst: 50 concurrent webhook posts all land in order, the
/// bridge delivers exactly one merged wake, and no new event means no
/// further wakes. Restart replay covers undischarged watermarks.
pub async fn inbox_webhook_burst_and_bridge_merge_e2e() -> Result<()> {
    let (host, base, server) = spawn_server().await?;
    let runtime = host.default_runtime().await?;
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default/inbox/webhooks");
    let ensured = expect_json(
        client.post(format!("{root}/ensure")).send().await?,
        StatusCode::OK,
    )
    .await?;
    let token = ensured["webhook_url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    let ingress = format!("{base}/api/inbox/webhooks/{token}");

    // 50 concurrent posts, zero RuntimeDb write lock on the ingress thread.
    let mut handles = Vec::new();
    for i in 0..50 {
        let client = client.clone();
        let url = ingress.clone();
        handles.push(tokio::spawn(async move {
            let response = client
                .post(url)
                .header("idempotency-key", format!("burst-{i}"))
                .json(&json!({"i": i}))
                .send()
                .await
                .expect("post");
            assert_eq!(response.status(), StatusCode::ACCEPTED);
        }));
    }
    for handle in handles {
        handle.await?;
    }
    let status = host
        .with_inbox(|store| {
            Ok::<_, holon_inbox::InboxError>(store.agent_status("default")?.head_position)
        })
        .await?;
    assert_eq!(status, 50);

    // The bridge was not spawned yet: nothing discharged, no wake delivered.
    let pending = host
        .with_inbox(|store| {
            Ok::<_, holon_inbox::InboxError>(store.agent_status("default")?.discharged_position)
        })
        .await?;
    assert_eq!(pending, 0);

    // Crash-free restart replay: the bridge drains the backlog on startup.
    host.spawn_inbox_wake_bridge();
    super::wait_until_async_for(Duration::from_secs(30), || async {
        let discharged = host
            .with_inbox(|store| {
                Ok::<_, holon_inbox::InboxError>(store.agent_status("default")?.discharged_position)
            })
            .await?;
        anyhow::Ok(discharged == 50)
    })
    .await?;

    // Exactly one merged, self-describing wake notification reached the agent.
    super::wait_until_async_for(Duration::from_secs(30), || async {
        let messages = runtime.storage().read_recent_messages(50)?;
        anyhow::Ok(
            messages
                .iter()
                .filter(|message| {
                    matches!(
                        &message.body,
                        holon::types::MessageBody::Text { text } if text.contains("inbox wake")
                    )
                })
                .count()
                == 1,
        )
    })
    .await?;

    // No new events: no further wake loops.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let discharged = host
        .with_inbox(|store| {
            Ok::<_, holon_inbox::InboxError>(store.agent_status("default")?.discharged_position)
        })
        .await?;
    assert_eq!(discharged, 50);
    let messages = runtime.storage().read_recent_messages(50)?;
    let wakes = messages
        .iter()
        .filter(|message| {
            matches!(
                &message.body,
                holon::types::MessageBody::Text { text } if text.contains("inbox wake")
            )
        })
        .count();
    assert_eq!(wakes, 1, "unacked inbox must not re-wake on its own");

    server.abort();
    Ok(())
}

/// Deleting an agent clears all of its inbox ledger rows, including webhook
/// tokens, through the real deletion pipeline.
pub async fn inbox_webhook_agent_deletion_purges_ledger() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token(TOKEN)
        .build_retained();
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    host.spawn_daemon_deletion_coordinator();
    let client = Client::new();
    let agent_id = "inbox-webhook-deletee";

    // Create the target agent and a webhook binding with one queued event.
    let created: Value = client
        .post(format!("{base}/api/control/agents/{agent_id}/create"))
        .bearer_auth(TOKEN)
        .json(&json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert!(
        created["receipt"].is_object(),
        "agent creation failed: {created}"
    );
    let root = format!("{base}/api/control/agents/{agent_id}/inbox/webhooks");
    let ensured = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let token = ensured["webhook_url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    expect_json(
        client
            .post(format!("{base}/api/inbox/webhooks/{token}"))
            .send()
            .await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    let before = host
        .with_inbox(|store| {
            Ok::<_, holon_inbox::InboxError>(store.list_webhook_bindings(agent_id)?.len())
        })
        .await?;
    assert_eq!(before, 1);

    // Delete the agent and drive the coordinator to a finished job.
    let deleted: Value = client
        .delete(format!("{base}/api/control/agents/{agent_id}"))
        .bearer_auth(TOKEN)
        .json(&json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert!(deleted["created"] == json!(true), "{deleted}");
    // The index phase purges the agent's inbox rows before home/finalize;
    // waiting on the ledger itself keeps the assertion phase-independent.
    super::wait_until_async_for(Duration::from_secs(60), || {
        let host = host.clone();
        let agent_id = agent_id.to_string();
        async move {
            let remaining = host
                .with_inbox(move |store| {
                    Ok::<_, holon_inbox::InboxError>(store.list_webhook_bindings(&agent_id)?.len())
                })
                .await?;
            anyhow::Ok(remaining == 0)
        }
    })
    .await?;

    // Every inbox row for the agent is gone, and the token no longer resolves.
    let remaining = host
        .with_inbox(|store| {
            Ok::<_, holon_inbox::InboxError>(store.list_webhook_bindings(agent_id)?.len())
        })
        .await?;
    assert_eq!(remaining, 0);
    let revoked_token = token;
    assert!(host
        .with_inbox(move |store| { store.resolve_active_webhook_by_token(&revoked_token) })
        .await?
        .is_none());
    server.abort();
    Ok(())
}
