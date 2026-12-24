use super::{
    spawn_server, spawn_server_with_config, spawn_server_with_runtime_config, TestConfigBuilder,
};
use anyhow::Result;
use chrono::Utc;
use holon::types::{
    AgentCapabilityFamily, AgentCapabilityPolicyRecord, AgentCapabilityPolicyRule,
    AgentPolicyEffect,
};
use holon_inbox::{
    Backpressure, BindingScope, InboxConfig, InboxError, IncomingEvent, IncomingPayload, Receipt,
    WakeClass,
};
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
    let entity = "v1:github:github.com:42:pr:7";
    let operation = "v1:github:github.com:42:pr:7:opened:1";
    // A direct webhook is opaque payload, not the plugin's typed event envelope.
    let payload = json!({"entityKey": entity, "operationKey": operation}).to_string();
    let first = expect_json(
        client
            .post(&ingress)
            .header("X-GitHub-Delivery", delivery_id)
            .header("x-holon-event", "push")
            .header("x-holon-group-key", "ci")
            .header("x-holon-subject", "repo/main")
            .header("x-holon-wake-class", "record_only")
            .body(payload.clone())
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
            .body(payload)
            .send()
            .await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    assert_eq!(replay["disposition"], "duplicate");
    assert_eq!(replay["entry_id"], first["entry_id"]);
    assert_eq!(replay["position"], first["position"]);

    let inbox = format!("{base}/api/control/agents/default/inbox");
    let id = first["entry_id"].as_str().expect("entry_id");
    let detail = expect_json(
        client
            .get(format!("{inbox}/entries/{id}"))
            .bearer_auth(TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(detail["metadata"]["entry"]["entry_id"], id);
    assert_eq!(detail["metadata"]["group_key"], "ci");
    assert!(detail["metadata"].get("entity_key").is_none());
    assert!(detail["metadata"].get("operation_key").is_none());
    for (field, key) in [("entity_key", entity), ("operation_key", operation)] {
        let matches = expect_json(
            client
                .get(format!("{inbox}/lookup"))
                .bearer_auth(TOKEN)
                .query(&[(field, key)])
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        assert_eq!(matches["entries"], json!([]));
    }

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
    let created_at_raw = items[0]["created_at"]
        .as_str()
        .expect("webhook list item created_at should be an RFC 3339 string");
    let updated_at_raw = items[0]["updated_at"]
        .as_str()
        .expect("webhook list item updated_at should be an RFC 3339 string");
    assert!(
        created_at_raw.ends_with('Z') && updated_at_raw.ends_with('Z'),
        "webhook timestamps should serialize as UTC RFC 3339: created_at={created_at_raw}, updated_at={updated_at_raw}"
    );
    let created_at = chrono::DateTime::parse_from_rfc3339(created_at_raw)?;
    let initial_updated_at = chrono::DateTime::parse_from_rfc3339(updated_at_raw)?;
    assert!(initial_updated_at >= created_at);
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
    assert_eq!(windowed["rotated"], false);
    let listed_after_update = expect_json(
        client.get(&root).bearer_auth(TOKEN).send().await?,
        StatusCode::OK,
    )
    .await?;
    let updated_item = &listed_after_update["items"][0];
    let created_after = chrono::DateTime::parse_from_rfc3339(
        updated_item["created_at"]
            .as_str()
            .expect("created_at after update"),
    )?;
    let updated_after = chrono::DateTime::parse_from_rfc3339(
        updated_item["updated_at"]
            .as_str()
            .expect("updated_at after update"),
    )?;
    assert_eq!(created_after, created_at);
    assert!(updated_after >= initial_updated_at);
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

pub async fn inbox_webhook_uses_mounted_payload_limit() -> Result<()> {
    const LIMIT: usize = 300 * 1024;
    for configured in [false, true] {
        let fixture = TestConfigBuilder::new().with_control_token(TOKEN).build();
        let mut config = fixture.config().clone();
        if configured {
            std::fs::write(
                &config.config_file_path,
                json!({"runtime": {"inbox_max_payload_bytes": LIMIT}}).to_string(),
            )?;
        }
        config.stored_config = holon::config::load_persisted_config_at(&config.config_file_path)?;
        let (host, base, server) = spawn_server_with_runtime_config(config).await?;
        host.mount_inbox().await?;
        let client = Client::new();
        let control = format!("{base}/api/control/agents/default/inbox");
        let ensured = expect_json(
            client
                .post(format!("{control}/webhooks/ensure"))
                .bearer_auth(TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        let advertised =
            reqwest::Url::parse(ensured["webhook_url"].as_str().expect("webhook_url"))?;
        // The fixture binds port 0; use the assigned listener address.
        let ingress = format!("{base}{}", advertised.path());
        let post = || {
            client
                .post(&ingress)
                .header("x-holon-wake-class", "record_only")
        };
        let read_ledger = || async {
            let status = expect_json(
                client
                    .get(format!("{control}/status"))
                    .bearer_auth(TOKEN)
                    .send()
                    .await?,
                StatusCode::OK,
            )
            .await?;
            let entries = expect_json(
                client
                    .get(format!("{control}/entries"))
                    .bearer_auth(TOKEN)
                    .send()
                    .await?,
                StatusCode::OK,
            )
            .await?;
            Ok::<_, anyhow::Error>((status, entries))
        };
        let first = expect_json(
            post().body(vec![b'x'; LIMIT]).send().await?,
            StatusCode::ACCEPTED,
        )
        .await?;
        assert_eq!(first["position"], 1);
        if !configured {
            server.abort();
            continue;
        }

        let chunked = |size| {
            // An unsized stream makes the HTTP/1.1 client send chunked data,
            // without a Content-Length header.
            let chunks = [vec![b'x'; LIMIT / 2], vec![b'x'; size - LIMIT / 2]];
            reqwest::Body::wrap_stream(futures_util::stream::iter(
                chunks.into_iter().map(Ok::<_, std::io::Error>),
            ))
        };
        let (status, entries) = read_ledger().await?;
        assert_eq!(status["head_position"], 1);
        assert_eq!(status["unread_count"], 1);
        assert_eq!(status["unread_bytes"], LIMIT);
        assert_eq!(entries["entries"].as_array().unwrap().len(), 1);
        let oversized = expect_json(
            post().body(vec![b'x'; LIMIT + 1]).send().await?,
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await?;
        assert_eq!(oversized["code"], "payload_too_large");
        assert_eq!(read_ledger().await?, (status, entries));

        let next = expect_json(
            post().body(chunked(LIMIT)).send().await?,
            StatusCode::ACCEPTED,
        )
        .await?;
        assert_eq!(next["position"], 2);
        let before = read_ledger().await?;
        let oversized = expect_json(
            post().body(chunked(LIMIT + 1)).send().await?,
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await?;
        assert_eq!(oversized["code"], "payload_too_large");
        assert_eq!(read_ledger().await?, before);

        let token = advertised
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .expect("webhook token")
            .to_owned();
        let store_token = token.clone();
        host.with_inbox(move |store| {
            let resolved = store
                .resolve_active_webhook_by_token(&store_token)?
                .expect("mounted binding");
            let binding = resolved.binding;
            let mut ingest = |size| {
                store.ingest(
                    BindingScope {
                        owner_agent_id: &binding.spec.owner_agent_id,
                        binding_id: &binding.spec.binding_id,
                        generation: binding.generation,
                    },
                    IncomingEvent {
                        external_event_id: None,
                        business_keys: Default::default(),
                        source: "webhook",
                        event_name: "direct",
                        subject: None,
                        group_key: None,
                        wake_class: WakeClass::RecordOnly,
                        summary: "direct store write",
                        provenance: &json!({}),
                        occurred_at: Utc::now(),
                        payload: Some(IncomingPayload {
                            content_type: "application/octet-stream",
                            bytes: &vec![b'x'; size],
                        }),
                    },
                    Utc::now(),
                )
            };
            assert!(matches!(ingest(LIMIT)?, Receipt::Inserted(entry) if entry.position == 3));
            assert!(matches!(
                ingest(LIMIT + 1),
                Err(InboxError::Backpressure(Backpressure::PayloadBytes))
            ));
            Ok(())
        })
        .await?;

        // Retired enqueue callback route is unmounted; wake alias enforces the mounted inbox limit.
        let retired = client
            .post(format!("{base}/api/callbacks/enqueue/not-a-real-token"))
            .body(vec![b'x'; 16])
            .send()
            .await?;
        assert_eq!(retired.status(), StatusCode::NOT_FOUND);

        let invalid_wake = client
            .post(format!("{base}/api/callbacks/wake/not-a-real-token"))
            .body(vec![b'x'; 16])
            .send()
            .await?;
        assert_eq!(invalid_wake.status(), StatusCode::FORBIDDEN);

        let wake_alias_url = format!("{base}/api/callbacks/wake/{token}");
        let wake_at_limit = client
            .post(&wake_alias_url)
            .header("x-holon-wake-class", "record_only")
            .body(vec![b'x'; LIMIT])
            .send()
            .await?;
        assert_eq!(wake_at_limit.status(), StatusCode::ACCEPTED);
        assert_eq!(
            wake_at_limit
                .headers()
                .get("deprecation")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
        let wake_oversized = client
            .post(&wake_alias_url)
            .header("x-holon-wake-class", "record_only")
            .body(vec![b'x'; LIMIT + 1])
            .send()
            .await?;
        assert_eq!(wake_oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

        // The existing config CLI uses this route when connected to the daemon.
        let key = "runtime.inbox_max_payload_bytes";
        for (update, expected_effect, persisted_limit) in [
            (json!({"key": key, "value": "0"}), "rejected", Some(LIMIT)),
            (
                json!({"key": key, "value": "1"}),
                "accepted_requires_restart",
                Some(1),
            ),
            (
                json!({"key": key, "unset": true}),
                "accepted_requires_restart",
                None,
            ),
        ] {
            let result = expect_json(
                client
                    .patch(format!("{base}/api/control/runtime/config"))
                    .bearer_auth(TOKEN)
                    .json(&json!({"updates": [update]}))
                    .send()
                    .await?,
                StatusCode::OK,
            )
            .await?;
            assert_eq!(result["results"][0]["effect"], expected_effect, "{result}");
            let persisted =
                holon::config::load_persisted_config_at(&host.config().config_file_path)?;
            assert_eq!(persisted.runtime.inbox_max_payload_bytes, persisted_limit);
            assert_eq!(
                host.with_inbox(|store| Ok(store.max_payload_bytes()))
                    .await?,
                LIMIT as u64
            );
        }
        server.abort();
    }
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

    // The mounted limit, not the unread quota, determines the 413 response.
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

/// A peer can manage the target's webhook only when the target allows it.
pub async fn inbox_webhook_control_caller_authorization_is_fail_closed() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token(TOKEN)
        .build_retained();
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default/inbox/webhooks");

    let cross = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .header(CALLER, "other")
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(cross["webhook_url"].is_string());

    let filters = json!({
        "receive": {"include": {"event_name": ["chat"]}},
        "wake": {"include": {"group_key": ["priority"]}}
    });
    let ensured = expect_json(
        client
            .post(format!("{root}/ensure"))
            .bearer_auth(TOKEN)
            .json(&json!({"filters": filters}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let listed = expect_json(
        client.get(&root).bearer_auth(TOKEN).send().await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(listed["items"][0]["filters"], filters);
    let peer_listed = expect_json(
        client
            .get(&root)
            .bearer_auth(TOKEN)
            .header(CALLER, "other")
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(peer_listed["items"][0]["filters"], filters);
    let ingress = format!(
        "{base}/api/inbox/webhooks/{}",
        ensured["webhook_url"]
            .as_str()
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap()
    );
    let ignored = expect_json(
        client
            .post(&ingress)
            .header("x-holon-event", "other")
            .body("fixture")
            .send()
            .await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    assert_eq!(ignored["disposition"], "filtered");
    assert!(ignored.get("entry_id").is_none());
    assert!(ignored.get("position").is_none());
    let silent = expect_json(
        client
            .post(&ingress)
            .header("x-holon-event", "chat")
            .header("x-holon-wake-class", "immediate")
            .body("fixture")
            .send()
            .await?,
        StatusCode::ACCEPTED,
    )
    .await?;
    assert_eq!(silent["disposition"], "inserted");
    assert_eq!(silent["position"], 1);
    let due = host
        .with_inbox(|store| store.list_due_agent_wakes(Utc::now()))
        .await?;
    assert!(due.is_empty());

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
    let peer_denied = expect_json(
        client
            .get(&root)
            .bearer_auth(TOKEN)
            .header(CALLER, "other")
            .send()
            .await?,
        StatusCode::FORBIDDEN,
    )
    .await?;
    assert_eq!(peer_denied["code"], "capability_denied");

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
    // Keep a pending ledger entry without racing deletion against a live turn.
    expect_json(
        client
            .post(format!("{base}/api/inbox/webhooks/{token}"))
            .header("x-holon-wake-class", "record_only")
            .body("pending entry")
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
