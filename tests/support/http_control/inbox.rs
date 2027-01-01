use super::{spawn_server_with_config, TestConfigBuilder};
use anyhow::Result;
use chrono::{TimeDelta, Utc};
use holon::types::{
    AgentCapabilityFamily, AgentCapabilityPolicyRecord, AgentCapabilityPolicyRule,
    AgentPolicyEffect,
};
use holon_inbox::{
    AgentStatus, BindingKind, BindingScope, BindingSpec, BindingStatus, BusinessKeys,
    IncomingEvent, IncomingPayload, NotifyPolicy, Receipt, WakeClass,
};
use reqwest::{Client, Response, StatusCode};
use serde_json::{json, Value};

const TOKEN: &str = "inbox-test-control-token";
const CALLER: &str = "x-holon-caller-agent-id";
const ENTITY: &str = "v1:github:github.com:42:pr:7";
const OPERATION: &str = "v1:github:github.com:42:pr:7:edited:19";

async fn expect_json(response: Response, status: StatusCode) -> Result<Value> {
    let actual = response.status();
    let body: Value = response.json().await?;
    assert_eq!(actual, status, "{body}");
    Ok(body)
}

pub async fn inbox_reads_and_acks_owner_scoped_ledger() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token(TOKEN)
        .build_retained();
    let inbox_db = config.runtime_db_path().with_file_name("inbox.db");
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    assert!(inbox_db.is_file());
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default/inbox");
    let get = |suffix: &str| client.get(format!("{root}/{suffix}")).bearer_auth(TOKEN);
    let ack = |body: Value| {
        client
            .post(format!("{root}/ack"))
            .bearer_auth(TOKEN)
            .json(&body)
    };
    let ok = StatusCode::OK;
    let conflict = StatusCode::CONFLICT;

    let empty = expect_json(get("status").send().await?, ok).await?;
    assert_eq!(empty, serde_json::to_value(AgentStatus::default())?);
    let absent = client
        .get(format!(
            "{base}/api/control/agents/missing-agent/inbox/status"
        ))
        .bearer_auth(TOKEN)
        .send()
        .await?;
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);

    let (ids, foreign) = host
        .with_inbox(|store| {
            let now = Utc::now();
            let mut insert =
                |owner: &'static str, binding: &'static str, rows: &[(&str, &[u8])]| {
                    let record = store.upsert_binding(
                        &BindingSpec {
                            binding_id: binding.into(),
                            owner_agent_id: owner.into(),
                            kind: BindingKind::ExternalTrigger,
                            notify_policy: NotifyPolicy::Quiet,
                            quiet_window_ms: 0,
                            max_hold_ms: 0,
                            status: BindingStatus::Active,
                            config: json!({}),
                        },
                        now,
                    )?;
                    let mut ids = Vec::new();
                    for (i, (content_type, bytes)) in rows.iter().enumerate() {
                        let receipt = store.ingest(
                            BindingScope {
                                owner_agent_id: owner,
                                binding_id: binding,
                                generation: record.generation,
                            },
                            IncomingEvent {
                                external_event_id: Some(&i.to_string()),
                                business_keys: if i < 2 {
                                    BusinessKeys::from_plugin(Some(ENTITY), Some(OPERATION))
                                } else {
                                    BusinessKeys::default()
                                },
                                source: "fixture",
                                event_name: "test",
                                subject: None,
                                group_key: Some(if i < 2 { "shared" } else { "last" }),
                                wake_class: WakeClass::RecordOnly,
                                summary: "inbox fixture",
                                provenance: &json!({"origin": "fixture"}),
                                occurred_at: now,
                                payload: Some(IncomingPayload {
                                    content_type,
                                    bytes,
                                }),
                            },
                            now,
                        )?;
                        let Receipt::Inserted(entry) = receipt else {
                            panic!("unexpected receipt: {receipt:?}")
                        };
                        ids.push(entry.entry_id);
                    }
                    Ok::<_, holon_inbox::InboxError>(ids)
                };
            Ok((
                insert(
                    "default",
                    "self-binding",
                    &[
                        (
                            "application/example+json; charset=UTF-8",
                            br#"{"number":42}"#,
                        ),
                        ("text/plain", "inbox text".as_bytes()),
                        ("application/octet-stream", &[0xff, 0x00]),
                    ],
                )?,
                insert("other", "other-binding", &[("text/plain", b"private")])?.remove(0),
            ))
        })
        .await?;

    let before = expect_json(get("status").send().await?, ok).await?;
    assert_eq!(before["head_position"], 3);
    assert_eq!(before["unread_count"], 3);
    assert_eq!(before["bindings"][0]["kind"], "external_trigger");
    assert_eq!(before["bindings"][0]["status"], "active");
    let first = expect_json(get("entries?limit=1").send().await?, ok).await?;
    assert_eq!(first["acked_count"], 0);
    assert!(first["entries"][0].get("latest_payload").is_none());
    let read = |suffix: &str, body: Value| {
        client
            .post(format!("{root}/entries{suffix}/read"))
            .bearer_auth(TOKEN)
            .json(&body)
    };
    let preview = expect_json(
        get("entries?include_payload=true&limit=1")
            .header(CALLER, "default")
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(
        preview["entries"][0]["latest_payload"]["payload_json"],
        json!({"number": 42})
    );
    assert_eq!(preview["acked_count"], 0);
    assert_eq!(
        preview,
        expect_json(
            read("", json!({"ack":false,"limit":1,"include_payload":true}))
                .header(CALLER, "default")
                .send()
                .await?,
            ok
        )
        .await?
    );
    assert!(read("", json!({})).send().await?.status().is_client_error());
    assert_eq!(
        first,
        expect_json(get("entries?limit=1").send().await?, ok).await?
    );
    assert_eq!(first["entries"][0]["latest"]["entry"]["entry_id"], ids[0]);
    assert_eq!(first["entries"][0]["latest"]["wake_class"], "record_only");
    assert_eq!(first["next_after_position"], 1);
    assert_eq!(first["has_more"], true);
    let lookup = |field: &str, value: &str| get("lookup").query(&[(field, value)]);
    let first_match = expect_json(
        lookup("entity_key", ENTITY)
            .query(&[("limit", 1)])
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(first_match["entries"][0]["entry"]["entry_id"], ids[0]);
    assert_eq!(first_match["entries"][0]["entry"]["position"], 1);
    assert_eq!(first_match["entries"][0]["source"], "fixture");
    assert_eq!(first_match["entries"][0]["entity_key"], ENTITY);
    assert_eq!(first_match["entries"][0]["operation_key"], OPERATION);
    assert!(first_match["entries"][0]["acked_at"].is_null());
    assert!(first_match["entries"][0].get("payload").is_none());
    assert_eq!(first_match["next_after_position"], 1);
    assert_eq!(first_match["has_more"], true);
    let tail = expect_json(
        lookup("entity_key", ENTITY)
            .query(&[("after_position", 1)])
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(tail["entries"].as_array().unwrap().len(), 1);
    assert_eq!(tail["entries"][0]["entry"]["entry_id"], ids[1]);
    assert_eq!(tail["next_after_position"], 2);
    assert_eq!(tail["has_more"], false);
    for query in [
        get("lookup"),
        lookup("entity_key", ENTITY).query(&[("operation_key", OPERATION)]),
        lookup("operation_key", "invalid"),
    ] {
        assert_eq!(query.send().await?.status(), StatusCode::BAD_REQUEST);
    }
    let grouped = expect_json(
        get("entries?group_by_key=true&group_key=shared&binding_id=self-binding")
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(grouped["entries"].as_array().unwrap().len(), 1);
    assert_eq!(grouped["entries"][0]["count"], 2);
    assert_eq!(grouped["entries"][0]["last_position"], 2);
    let response = get("context?position=2&before=1&after=0")
        .header(CALLER, "default")
        .send()
        .await?;
    assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    let window = expect_json(response, ok).await?;
    assert_eq!(window["anchor_position"], 2);
    assert_eq!(window["scope"], "same_conversation");
    assert_eq!(window["entries"].as_array().unwrap().len(), 2);
    assert_eq!(window["entries"][0]["entry"]["entry_id"], ids[0]);
    assert_eq!(window["entries"][1]["entry"]["entry_id"], ids[1]);
    assert_eq!(window["before"], "natural_end");
    assert_eq!(window["after"], "natural_end");
    assert_eq!(
        expect_json(get("context?position=2").send().await?, ok).await?,
        window
    );
    for query in [
        "position=2&before=51",
        "position=2&after=-1",
        "position=2&ack_through=2",
        "before=0",
    ] {
        assert_eq!(
            get(&format!("context?{query}")).send().await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    for position in [2, 4] {
        let path = format!("context?position={position}");
        let direct = get(&path).send().await?;
        let peer = get(&path).header(CALLER, "other").send().await?;
        assert_eq!(peer.status(), direct.status());
        assert_eq!(peer.json::<Value>().await?, direct.json::<Value>().await?);
    }
    assert_eq!(expect_json(get("status").send().await?, ok).await?, before);
    assert_eq!(
        get("entries?ack_through=3").send().await?.status(),
        StatusCode::BAD_REQUEST
    );

    for (id, (name, value, size)) in ids.iter().zip([
        ("payload_json", json!({"number":42}), 13),
        ("payload_text", json!("inbox text"), 10),
        ("payload_base64", json!("/wA="), 2),
    ]) {
        let response = get(&format!("entries/{id}"))
            .header(CALLER, "default")
            .send()
            .await?;
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
        let detail = expect_json(response, ok).await?;
        assert_eq!(detail["acked_count"], 0);
        assert_eq!(
            detail,
            expect_json(
                read(&format!("/{id}"), json!({"ack":false}))
                    .header(CALLER, "default")
                    .send()
                    .await?,
                ok
            )
            .await?
        );
        assert_eq!(detail["payload"][name], value);
        assert_eq!(detail["payload"].as_object().unwrap().len(), 4);
        assert_eq!(
            detail["payload"]["payload_sha256"].as_str().unwrap().len(),
            64
        );
        assert_eq!(detail["payload"]["payload_size"], size);
        assert!(detail["metadata"]["acked_at"].is_null(), "{detail}");
    }
    for id in ["missing", foreign.as_str()] {
        assert_eq!(
            get(&format!("entries/{id}")).send().await?.status(),
            StatusCode::NOT_FOUND
        );
    }

    for body in [
        json!({"entry_ids": [ids[0]], "through_position": 3}),
        json!({"entry_ids": [ids[0]], "read_next": {}}),
        json!({}),
    ] {
        assert!(ack(body).send().await?.status().is_client_error());
    }
    assert_eq!(expect_json(get("status").send().await?, ok).await?, before);
    let detail = expect_json(
        read(&format!("/{}", ids[0]), json!({"ack":true}))
            .header(CALLER, "other")
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(detail["acked_count"], 1);
    assert!(detail["metadata"]["acked_at"].is_string());
    assert_eq!(detail["payload"]["payload_json"], json!({"number": 42}));
    let by_id = json!({"entry_ids": [ids[0], ids[0], foreign]});
    assert_eq!(
        expect_json(ack(by_id.clone()).send().await?, ok).await?,
        json!({"ok": true, "agent_id": "default", "acked_count": 0, "page": null}),
    );
    assert_eq!(
        expect_json(ack(by_id).send().await?, ok).await?["acked_count"],
        0
    );
    let as_self = expect_json(
        lookup("operation_key", OPERATION)
            .header(CALLER, "default")
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(as_self["entries"].as_array().unwrap().len(), 2);
    assert_eq!(as_self["entries"][0]["entry"]["entry_id"], ids[0]);
    assert!(as_self["entries"][0]["acked_at"].is_string());
    assert_eq!(as_self["entries"][1]["entry"]["entry_id"], ids[1]);
    assert!(as_self["entries"][1]["acked_at"].is_null());

    // The filter applies only to the next page, not to the ACK prefix.
    let atomic = json!({"through_position": 2, "read_next": {"group_key":"last", "limit":1}});
    let result = expect_json(ack(atomic.clone()).send().await?, ok).await?;
    assert_eq!(result["acked_count"], 1);
    assert_eq!(
        result["page"]["entries"][0]["latest"]["entry"]["entry_id"],
        ids[2]
    );
    assert_eq!(result["page"]["next_after_position"], 3);
    assert_eq!(
        expect_json(ack(atomic).send().await?, ok).await?["acked_count"],
        0
    );
    let all = expect_json(get("entries?include_acked=true").send().await?, ok).await?;
    assert!(all["entries"][1]["latest"]["acked_at"].is_string());
    assert_eq!(
        expect_json(get("status").send().await?, ok).await?["unread_count"],
        1
    );

    host.with_inbox(|store| {
        store.prune_retained(Utc::now() + TimeDelta::seconds(1), TimeDelta::zero())
    })
    .await?;
    let status = expect_json(get("status").send().await?, ok).await?;
    assert_eq!(status["retained_floor_position"], 2);
    assert_eq!(status["unread_count"], 1);
    let expired = expect_json(
        get("context?position=2").send().await?,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let absent = expect_json(
        get("context?position=4").send().await?,
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert_eq!(expired, absent);
    assert!(expired.get("retained_floor_position").is_none());
    let retained = expect_json(get("context?position=3").send().await?, ok).await?;
    assert_eq!(retained["retained_floor_position"], 2);
    assert_eq!(retained["before"], "retention_truncated");
    assert_eq!(retained["after"], "natural_end");
    for query in ["entries", "entries?include_acked=true"] {
        let omitted = expect_json(get(query).send().await?, ok).await?;
        assert_eq!(omitted["entries"].as_array().unwrap().len(), 1);
        assert_eq!(omitted["entries"][0]["latest"]["entry"]["entry_id"], ids[2]);
        assert_eq!(omitted["entries"][0]["latest"]["entry"]["position"], 3);
        assert_eq!(omitted["next_after_position"], 3);
        assert_eq!(omitted["has_more"], false);
    }
    let omitted_empty = expect_json(get("entries?group_key=missing").send().await?, ok).await?;
    assert_eq!(omitted_empty["entries"].as_array().unwrap().len(), 0);
    assert!(omitted_empty["last_position"].is_null());
    assert_eq!(omitted_empty["next_after_position"], 2);
    assert_eq!(omitted_empty["has_more"], false);
    for cursor in [0, 1] {
        let gap = expect_json(
            get(&format!("entries?after_position={cursor}"))
                .send()
                .await?,
            conflict,
        )
        .await?;
        assert_eq!(gap["code"], "gap_detected");
        assert_eq!(gap["retained_floor_position"], 2);
    }
    let at_floor = expect_json(get("entries?after_position=2").send().await?, ok).await?;
    assert_eq!(at_floor["next_after_position"], 3);
    let read_next_at_floor = expect_json(
        ack(json!({"through_position": 2, "read_next": {}}))
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(read_next_at_floor["acked_count"], 0);
    assert_eq!(
        read_next_at_floor["page"]["entries"][0]["latest"]["entry"]["entry_id"],
        ids[2]
    );
    assert_eq!(read_next_at_floor["page"]["next_after_position"], 3);
    let read_next_below_floor = expect_json(
        ack(json!({"through_position": 1, "read_next": {}}))
            .send()
            .await?,
        conflict,
    )
    .await?;
    assert_eq!(read_next_below_floor["code"], "gap_detected");
    assert_eq!(read_next_below_floor["retained_floor_position"], 2);
    let rollback = expect_json(
        ack(json!({"through_position": 3, "read_next":{"after_position": 0}}))
            .send()
            .await?,
        conflict,
    )
    .await?;
    assert_eq!(rollback["code"], "gap_detected");
    for body in [
        json!({"through_position":4}),
        json!({"through_position":4, "read_next":{"after_position":0}}),
    ] {
        let beyond = expect_json(ack(body).send().await?, conflict).await?;
        assert_eq!(beyond["code"], "position_beyond_head");
        assert_eq!(beyond["head_position"], 3);
    }
    let page = expect_json(
        read("", json!({"ack":true,"include_payload":true}))
            .send()
            .await?,
        ok,
    )
    .await?;
    assert_eq!(page["acked_count"], 1, "failed atomic ACK must not commit");
    assert!(page["entries"][0]["latest"]["acked_at"].is_string());
    assert_eq!(page["entries"][0]["latest_payload"]["truncated"], true);
    assert_eq!(
        expect_json(ack(json!({"through_position":3})).send().await?, ok).await?["acked_count"],
        0
    );
    assert_eq!(
        expect_json(get("status").send().await?, ok).await?["unread_count"],
        0
    );
    let empty_after_ack = expect_json(get("entries").send().await?, ok).await?;
    assert_eq!(empty_after_ack["entries"].as_array().unwrap().len(), 0);
    assert!(empty_after_ack["last_position"].is_null());
    assert_eq!(empty_after_ack["next_after_position"], 2);
    assert_eq!(empty_after_ack["has_more"], false);
    let include_acked_after_ack =
        expect_json(get("entries?include_acked=true").send().await?, ok).await?;
    assert_eq!(
        include_acked_after_ack["entries"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        include_acked_after_ack["entries"][0]["latest"]["entry"]["entry_id"],
        ids[2]
    );
    assert_eq!(include_acked_after_ack["next_after_position"], 3);
    server.abort();
    Ok(())
}

pub async fn inbox_requires_control_auth_and_valid_self_declarations() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_token(TOKEN)
        .build_retained();
    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default/inbox");
    let status = format!("{root}/status");
    let ack = format!("{root}/ack");
    let lookup = format!("{root}/lookup?entity_key={ENTITY}");
    host.mount_inbox().await?;
    assert_eq!(
        client
            .get(&status)
            .header(CALLER, "default")
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    for (method, url) in [
        (reqwest::Method::GET, status.clone()),
        (reqwest::Method::GET, format!("{root}/entries")),
        (reqwest::Method::GET, format!("{root}/entries/missing")),
        (reqwest::Method::POST, format!("{root}/entries/read")),
        (
            reqwest::Method::POST,
            format!("{root}/entries/missing/read"),
        ),
        (reqwest::Method::GET, lookup.clone()),
        (reqwest::Method::POST, ack.clone()),
    ] {
        let request = || client.request(method.clone(), &url).bearer_auth(TOKEN);
        let direct = request().send().await?;
        let peer = request().header(CALLER, "other").send().await?;
        assert_eq!(peer.status(), direct.status());
        assert_eq!(peer.bytes().await?, direct.bytes().await?);
    }
    assert_eq!(
        client.get(lookup).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    for value in ["", "default,other"] {
        assert_eq!(
            client
                .get(&status)
                .bearer_auth(TOKEN)
                .header(CALLER, value)
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let invalid_utf8 = reqwest::header::HeaderValue::from_bytes(&[0xff])?;
    assert_eq!(
        client
            .get(&status)
            .bearer_auth(TOKEN)
            .header(CALLER, invalid_utf8)
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .get(&status)
            .bearer_auth(TOKEN)
            .header(CALLER, "default")
            .header(CALLER, "default")
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );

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
    let own = expect_json(
        client
            .get(&status)
            .bearer_auth(TOKEN)
            .header(CALLER, "default")
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(own["head_position"], 0);
    let own_ack = expect_json(
        client
            .post(&ack)
            .bearer_auth(TOKEN)
            .header(CALLER, "default")
            .json(&json!({"through_position":0, "read_next":{}}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(own_ack["acked_count"], 0);
    assert_eq!(own_ack["page"]["entries"], json!([]));
    server.abort();
    Ok(())
}
