//! End-to-end HTTP + CLI contract tests for #5575 (explicit control-plane force
//! delete, #5203 peer admission parity across caller declarations, zero-side-effect
//! preview, confirmation validation, durable record lookup) and #5574 HTTP resolve.

mod support;

use anyhow::Result;
use chrono::Utc;
use holon::{
    host::RuntimeHost,
    types::{
        AgentCanonicalDurability, AgentCanonicalRecordSet, AgentDurability, AgentDurabilityRecord,
        AgentIdentityRecord, AgentKind, AgentLifecycleAttachment, AgentLifecycleAttachmentRecord,
        AgentLineageCreationCause, AgentLineageRecord, AgentOwnership, AgentProfilePreset,
        AgentRegistryStatus, AgentState, AgentStatus, AgentSupervisionRecord,
        AgentSupervisionState, AgentVisibility, TaskKind, TaskRecord, TaskStatus,
        HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AGENT_ID_HEADER, HOLON_CALLER_AUTHORITY_CLASS_ENV,
    },
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};
use support::{spawn_server_with_config, TestConfigBuilder, TestServerHandle};
use tokio::process::Command;

const TOKEN: &str = "force-delete-peer-token";
const PEER_A: &str = "peer-a";

struct Fixture {
    host: RuntimeHost,
    base: String,
    _server: TestServerHandle,
    home: tempfile::TempDir,
    http: Client,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let mut config = TestConfigBuilder::new()
            .with_control_token(TOKEN)
            .build_retained();
        support::persist_reload_config(&mut config)?;
        let (host, base, server) = spawn_server_with_config(config).await?;
        host.spawn_daemon_deletion_coordinator();
        host.create_named_agent(PEER_A, None).await?;
        Ok(Self {
            host,
            base,
            _server: server,
            home: tempfile::tempdir()?,
            http: Client::new(),
        })
    }

    fn seed_supervised_child(&self, child_id: &str) -> Result<AgentIdentityRecord> {
        let parent_id = self.host.config().default_agent_id.clone();
        let now = Utc::now();
        let task_id = format!("task:spawn:{child_id}");
        let mut identity = AgentIdentityRecord::new(
            child_id,
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(parent_id.clone()),
            Some(task_id.clone()),
        );
        identity.durability = Some(AgentDurability::Ephemeral);
        identity.created_at = now - chrono::Duration::seconds(30);
        identity.updated_at = identity.created_at;

        let relations = AgentCanonicalRecordSet {
            lineage: Some(AgentLineageRecord {
                child_agent_id: child_id.into(),
                parent_agent_id: parent_id.clone(),
                creation_cause: AgentLineageCreationCause::LegacySpawn,
                revision: identity.revision,
                created_at: identity.created_at,
            }),
            supervision: Some(AgentSupervisionRecord {
                supervision_id: format!("sup:{child_id}"),
                supervisor_agent_id: parent_id.clone(),
                child_agent_id: child_id.into(),
                delegated_from_work_item_id: None,
                delegated_from_task_id: Some(task_id.clone()),
                state: AgentSupervisionState::Active,
                revision: identity.revision,
                created_at: identity.created_at,
                updated_at: identity.updated_at,
                supervisor_incarnation: Some(1),
                child_incarnation: Some(identity.incarnation),
                closed_at: None,
                close_reason: None,
            }),
            durability: Some(AgentDurabilityRecord {
                agent_id: child_id.into(),
                durability: AgentCanonicalDurability::Ephemeral,
                revision: identity.revision,
                created_at: identity.created_at,
            }),
            lifecycle_attachment: Some(AgentLifecycleAttachmentRecord {
                agent_id: child_id.into(),
                attachment: AgentLifecycleAttachment::SupervisionAttached,
                revision: identity.revision,
                created_at: identity.created_at,
            }),
            capability_policy: None,
            message_policy: None,
        };

        let mut state = AgentState::new(child_id);
        state.status = AgentStatus::Asleep;
        state.sleeping_until = Some(now - chrono::Duration::days(30));

        // Seed the supervising task before the identity so the deletion
        // coordinator's legacy residue scan never observes an active
        // supervised child whose delegated task record is missing. Keep the
        // task non-terminal so the scan skips it instead of creating a real
        // deletion job for a fixture-only child.
        self.host.runtime_db().tasks().upsert(&TaskRecord {
            id: task_id,
            agent_id: parent_id,
            kind: TaskKind::ChildAgentTask,
            status: TaskStatus::Running,
            created_at: identity.created_at,
            updated_at: identity.updated_at,
            parent_message_id: None,
            work_item_id: None,
            summary: Some(format!("seed supervised child {child_id}")),
            detail: Some(json!({ "child_agent_id": child_id })),
            recovery: None,
        })?;
        self.host
            .runtime_db()
            .agent_identities()
            .create_with_relations(&identity, &relations)?;
        self.host
            .runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
        Ok(identity)
    }

    fn cli_command(&self, caller: Option<&str>, args: &[&str]) -> Command {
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
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        }
        cmd
    }

    async fn send_delete(
        &self,
        token: Option<&str>,
        caller: Option<&str>,
        agent_id: &str,
        body: &Value,
    ) -> Result<(StatusCode, Value)> {
        let mut req = self
            .http
            .request(
                Method::DELETE,
                format!("{}/api/control/agents/{agent_id}", self.base),
            )
            .json(body);
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        if let Some(caller) = caller {
            req = req.header(HOLON_CALLER_AGENT_ID_HEADER, caller);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let json: Value = resp.json().await?;
        Ok((status, json))
    }

    fn legacy_ambiguity_audit_count(&self, child_id: &str) -> Result<i64> {
        let conn = self.host.runtime_db().connection()?;
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM audit_events
             WHERE kind = 'legacy_deletion_repair_ambiguous'
               AND (agent_id = ?1 OR instr(data_json, ?1) > 0)",
            [child_id],
            |r| r.get(0),
        )?)
    }

    fn db_identity_status(&self, agent_id: &str) -> Result<AgentRegistryStatus> {
        let record = self
            .host
            .runtime_db()
            .agent_identities()
            .latest_all()?
            .into_iter()
            .find(|r| r.agent_id == agent_id)
            .ok_or_else(|| anyhow::anyhow!("missing identity {agent_id}"))?;
        Ok(record.status)
    }

    async fn get_deletion_record(&self, deletion_id: &str) -> Result<(StatusCode, Value)> {
        let resp = self
            .http
            .get(format!(
                "{}/api/control/agent-deletions/{deletion_id}",
                self.base
            ))
            .bearer_auth(TOKEN)
            .send()
            .await?;
        let status = resp.status();
        let json: Value = resp.json().await?;
        Ok((status, json))
    }
}

#[tokio::test]
async fn force_delete_rejects_unauthorized_before_target_lookup_without_leaking_existence(
) -> Result<()> {
    let f = Fixture::new().await?;
    let existing = f.seed_supervised_child("auth-check-child")?;
    let missing = "does-not-exist-child";

    // Even when X-Holon-Caller-Agent-Id claims to be the supervisor ("default"),
    // missing or bad credentials MUST be rejected with 401 before target lookup,
    // producing identical responses for existing and non-existent targets.
    for body in [
        json!({ "force": true, "dry_run": true }),
        json!({
            "force": true,
            "confirm": true,
            "expected_incarnation": existing.incarnation,
            "reason": "unauthorized attempt"
        }),
    ] {
        let (st_existing, body_existing) = f
            .send_delete(None, Some("default"), &existing.agent_id, &body)
            .await?;
        let (st_missing, body_missing) =
            f.send_delete(None, Some("default"), missing, &body).await?;
        assert_eq!(st_existing, StatusCode::UNAUTHORIZED);
        assert_eq!(st_missing, StatusCode::UNAUTHORIZED);
        assert_eq!(
            body_existing, body_missing,
            "unauthorized response must not leak whether target exists"
        );
    }

    // Target must remain completely untouched.
    assert_eq!(
        f.db_identity_status(&existing.agent_id)?,
        AgentRegistryStatus::Active
    );
    Ok(())
}

#[tokio::test]
async fn seeded_supervised_children_do_not_emit_legacy_deletion_ambiguity() -> Result<()> {
    let f = Fixture::new().await?;
    let child_ids = ["seed-scan-child-0", "seed-scan-child-1"];
    for child_id in child_ids {
        f.seed_supervised_child(child_id)?;
    }
    // Observe several legacy residue drain intervals (200ms each).
    tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
    for child_id in child_ids {
        assert_eq!(
            f.legacy_ambiguity_audit_count(child_id)?,
            0,
            "seeded supervised child {child_id} must not emit legacy_deletion_repair_ambiguous"
        );
    }
    Ok(())
}

#[tokio::test]
async fn force_delete_http_and_cli_obey_5203_peer_parity_zero_side_effect_preview_and_validation(
) -> Result<()> {
    let f = Fixture::new().await?;

    // Validation checks: missing confirm, missing reason, missing incarnation, malformed caller.
    let child_val = f.seed_supervised_child("val-check-child")?;
    let (st, _) = f
        .send_delete(
            Some(TOKEN),
            None,
            &child_val.agent_id,
            &json!({ "force": true, "expected_incarnation": 1, "reason": "no confirm" }),
        )
        .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = f
        .send_delete(
            Some(TOKEN),
            None,
            &child_val.agent_id,
            &json!({ "force": true, "confirm": true, "expected_incarnation": 1, "reason": "   " }),
        )
        .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = f
        .send_delete(
            Some(TOKEN),
            None,
            &child_val.agent_id,
            &json!({ "force": true, "confirm": true, "reason": "missing incarnation" }),
        )
        .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = f
        .send_delete(
            Some(TOKEN),
            Some("bad caller with spaces"),
            &child_val.agent_id,
            &json!({ "force": true, "dry_run": true }),
        )
        .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // #5203 Peer parity matrix over HTTP: explicit target B with
    // (1) no declaration, (2) caller A, (3) caller B.
    for (idx, caller_kind) in ["none", "peer_a", "target_b"].into_iter().enumerate() {
        let child_id = format!("peer-http-child-{idx}");
        let child = f.seed_supervised_child(&child_id)?;
        let caller = match caller_kind {
            "none" => None,
            "peer_a" => Some(PEER_A),
            "target_b" => Some(child_id.as_str()),
            _ => unreachable!(),
        };

        // Read-only preview MUST have zero side effects (snapshot before vs after).
        let read_snapshot = || -> Result<(String, Option<String>, i64, i64, i64)> {
            let conn = f.host.runtime_db().connection()?;
            let id_payload: String = conn.query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                [&child_id],
                |r| r.get(0),
            )?;
            let st_payload: Option<String> = conn
                .query_row(
                    "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
                    [&child_id],
                    |r| r.get(0),
                )
                .ok();
            let jobs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM agent_deletion_jobs WHERE agent_id = ?1",
                [&child_id],
                |r| r.get(0),
            )?;
            let force_audits: i64 = conn.query_row(
                "SELECT COUNT(*) FROM agent_force_delete_audits WHERE agent_id = ?1",
                [&child_id],
                |r| r.get(0),
            )?;
            let audit_events: i64 = conn.query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1 OR instr(data_json, ?1) > 0",
                [&child_id],
                |r| r.get(0),
            )?;
            Ok((id_payload, st_payload, jobs, force_audits, audit_events))
        };
        let before_snapshot = read_snapshot()?;
        let (st, preview_resp) = f
            .send_delete(
                Some(TOKEN),
                caller,
                &child_id,
                &json!({ "force": true, "dry_run": true }),
            )
            .await?;
        assert_eq!(st, StatusCode::OK, "{preview_resp}");
        assert_eq!(preview_resp["preview"]["eligible"], true);
        let token = preview_resp["preview"]["confirmation_token"]
            .as_str()
            .expect("confirmation_token")
            .to_owned();
        let after_snapshot = read_snapshot()?;
        assert_eq!(
            after_snapshot, before_snapshot,
            "dry_run preview must leave identity, state, jobs, and audit tables byte-identical"
        );
        assert_eq!(
            f.db_identity_status(&child_id)?,
            AgentRegistryStatus::Active,
            "dry_run preview must not fence identity"
        );
        assert!(
            f.host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(&child_id)?
                .is_none(),
            "dry_run preview must not create a deletion job"
        );

        // Submit force delete with same credentials -> identical admission outcome across all 3 callers.
        let (st, submit_resp) = f
            .send_delete(
                Some(TOKEN),
                caller,
                &child_id,
                &json!({
                    "force": true,
                    "confirm": true,
                    "expected_incarnation": child.incarnation,
                    "reason": format!("peer parity test {caller_kind}"),
                    "confirmation_token": token,
                }),
            )
            .await?;
        assert_eq!(st, StatusCode::OK, "{submit_resp}");
        assert_eq!(submit_resp["created"], true);
        assert_eq!(submit_resp["outcome"], "accepted");
        assert_eq!(submit_resp["identity"]["status"], "deleting");
        let deletion_id = submit_resp["job"]["deletion_id"]
            .as_str()
            .expect("deletion_id")
            .to_owned();

        // Wait for the live daemon deletion coordinator to finish the job, then
        // query durable record via HTTP after deletion completes.
        let mut rec_json = Value::Null;
        for _ in 0..100 {
            let (rec_status, body) = f.get_deletion_record(&deletion_id).await?;
            assert_eq!(rec_status, StatusCode::OK, "{body}");
            if body["record"]["status"] == "completed" {
                rec_json = body;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(rec_json["record"]["status"], "completed", "{rec_json}");
        let audit = &rec_json["record"]["force_delete_audit"];
        assert_eq!(audit["event_kind"], "agent_force_delete_requested");
        assert_eq!(audit["control_principal"], "static_control_operator");
        assert_eq!(audit["declared_caller_agent_id"].as_str(), caller);
    }

    // Real CLI parity & non-interactive flag enforcement across [None, Some(PEER_A), Some(target)].
    for (idx, caller_kind) in ["none", "peer_a", "target_b"].into_iter().enumerate() {
        let child_id = format!("peer-cli-child-{idx}");
        f.seed_supervised_child(&child_id)?;
        let caller = match caller_kind {
            "none" => None,
            "peer_a" => Some(PEER_A),
            "target_b" => Some(child_id.as_str()),
            _ => unreachable!(),
        };

        // Preview via CLI
        let out = f
            .cli_command(
                caller,
                &[
                    "agent",
                    "delete",
                    &child_id,
                    "--force",
                    "--dry-run",
                    "--json",
                ],
            )
            .output()
            .await?;
        assert!(
            out.status.success(),
            "CLI dry-run failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let preview_val: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(preview_val["preview"]["eligible"], true);
        let token = preview_val["preview"]["confirmation_token"]
            .as_str()
            .unwrap()
            .to_owned();

        // Missing --expected-incarnation in non-interactive --yes mode MUST fail.
        let bad = f
            .cli_command(
                caller,
                &[
                    "agent",
                    "delete",
                    &child_id,
                    "--force",
                    "--yes",
                    "--reason",
                    "missing incarnation",
                ],
            )
            .output()
            .await?;
        assert!(!bad.status.success());

        // Valid non-interactive CLI force delete
        let out = f
            .cli_command(
                caller,
                &[
                    "agent",
                    "delete",
                    &child_id,
                    "--force",
                    "--expected-incarnation",
                    "1",
                    "--yes",
                    "--reason",
                    "cli peer parity",
                    "--confirmation-token",
                    &token,
                    "--json",
                ],
            )
            .output()
            .await?;
        assert!(
            out.status.success(),
            "CLI force delete failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let resp_val: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(resp_val["outcome"], "accepted");
        assert_eq!(resp_val["identity"]["status"], "deleting");
        let deletion_id = resp_val["job"]["deletion_id"].as_str().unwrap().to_owned();

        // Inspect durable record via CLI `holon agent deletions --deletion-id <id> --json`
        let rec_out = f
            .cli_command(
                caller,
                &[
                    "agent",
                    "deletions",
                    "--deletion-id",
                    &deletion_id,
                    "--json",
                ],
            )
            .output()
            .await?;
        assert!(
            rec_out.status.success(),
            "CLI deletions --deletion-id failed: {}",
            String::from_utf8_lossy(&rec_out.stderr)
        );
        let rec_val: Value = serde_json::from_slice(&rec_out.stdout)?;
        assert_eq!(
            rec_val["record"]["force_delete_audit"]["declared_caller_agent_id"].as_str(),
            caller
        );
    }
    Ok(())
}
