//! HTTP contract tests for #5602:
//! - Default vs explicit `include_incomplete=true` + `execution_root_id` query separation
//!   preserving authenticated-operator permission gates;
//! - Read-only visibility after handoff before identity completion without enabling disposal;
//! - Post-completion resource retention & failure leaving identity terminal state unchanged;
//! - Post-purge and post-reincarnation durable verification of both original identity conclusion
//!   and unresolved/settled resources via `/control/agent-deletions/{deletion_id}` and
//!   `/control/agent-deletions/resources`;
//! - Peer control-plane matrix for `/control/agents/{agent_id}/deletion/migrate-policy-preflight`
//!   and `POST /control/agents/{agent_id}/deletion/resolve` (`migrate_handoff_policy`).

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use chrono::Utc;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::config::ControlAuthMode;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::{
    AgentDeletionFailureKind, AgentDeletionPhase, AgentDeletionStatus, AgentRegistryStatus,
    ExecutionRootEntry, WorkspaceOccupancyRecord, HOLON_CALLER_AGENT_ID_HEADER,
};

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    caller: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(caller) = caller {
        builder = builder.header(HOLON_CALLER_AGENT_ID_HEADER, caller);
    }
    let req = if let Some(body) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

fn auth_host_and_apps() -> (
    tempfile::TempDir,
    crate::host::RuntimeHost,
    axum::Router,
    axum::Router,
) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    config.control_token = Some("op-secret-5602".into());
    config.control_auth_mode = ControlAuthMode::Required;
    let host = crate::host::RuntimeHost::new_with_provider(
        config,
        std::sync::Arc::new(crate::provider::StubProvider::new("ok")),
    )
    .unwrap();
    host.ensure_default_agent_identity().unwrap();
    let tcp_app = crate::http::router(crate::http::AppState::for_tcp(host.clone()));
    let mut local_tcp_state = crate::http::AppState::for_tcp(host.clone());
    local_tcp_state.require_control_token = false;
    let local_tcp_app = crate::http::router(local_tcp_state);
    (home, host, tcp_app, local_tcp_app)
}

#[tokio::test]
async fn deletion_resources_http_contract_default_vs_incomplete_and_reincarnation() {
    let (_home, host, tcp_app, unix_app) = auth_host_and_apps();
    let db = host.runtime_db();
    let parent = host.config().default_agent_id.clone();
    let agent_id = "subagent_http_5602".to_string();
    let child = fixture::seed_supervised_ephemeral_child(&host, &parent, &agent_id).unwrap();

    // Seed an active worktree selection with missing worktree metadata -> ownership_unproven.
    let root = ExecutionRootEntry {
        execution_root_id: "er-http-5602".into(),
        workspace_id: "ws-http-5602".into(),
        filesystem_path: std::path::PathBuf::from("/tmp/er-http-5602"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        created_at: Utc::now() - chrono::Duration::seconds(5),
        removed_at: None,
        worktree: None,
    };
    db.execution_root_entries().upsert(&root).unwrap();
    let mut state = db
        .agent_states()
        .latest(&agent_id)
        .unwrap()
        .unwrap_or_else(|| holon_domain::AgentState::new(agent_id.clone()));
    state.attached_workspaces.push("ws-http-5602".into());
    state.active_workspace_entry = Some(holon_domain::ActiveWorkspaceEntry {
        workspace_id: "ws-http-5602".into(),
        workspace_anchor: std::path::PathBuf::from("/tmp/ws-http-5602"),
        execution_root_id: "er-http-5602".into(),
        execution_root: std::path::PathBuf::from("/tmp/er-http-5602"),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: std::path::PathBuf::from("/tmp/er-http-5602"),
        occupancy_id: Some("occ-http-5602".into()),
        projection_metadata: None,
    });
    db.agent_states().upsert_for_fixture(&state).unwrap();
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-http-5602".into(),
            execution_root_id: "er-http-5602".into(),
            workspace_id: "ws-http-5602".into(),
            holder_agent_id: agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        })
        .unwrap();

    // Begin deletion, run through handoff, then park at Home BEFORE completion.
    let (_, job, _) = host
        .begin_public_agent_deletion(&agent_id, false, "operator")
        .await
        .unwrap();
    let del_id = job.deletion_id.clone();
    // Drive Workspace handoff through real pipeline by parking Home via symlink first.
    let home_dir = host.agent_data_dir(&agent_id);
    if home_dir.exists() {
        std::fs::remove_dir_all(&home_dir).unwrap();
    }
    if let Some(parent) = home_dir.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    #[cfg(unix)]
    {
        let symlink_target = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(symlink_target.path(), &home_dir).unwrap();
        let _ = fixture::execute_deletion_job_for_agent(&host, &agent_id).await;
        std::fs::remove_file(&home_dir).unwrap();
    }

    // 1. Permission gates unchanged: unauthenticated TCP gets 401 and local
    //    unauthenticated TCP (`ControlAdmission::Local`) gets 403 even with
    //    `include_incomplete=true`!
    let (status, _) = send_json(
        &tcp_app,
        "GET",
        "/api/control/agent-deletions/resources?include_incomplete=true",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send_json(
        &unix_app,
        "GET",
        "/api/control/agent-deletions/resources?include_incomplete=true",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 2. Default query hides handed-off incomplete identity (preserves default contract!).
    let (status, body) = send_json(
        &tcp_app,
        "GET",
        "/api/control/agent-deletions/resources",
        Some("op-secret-5602"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    // 3. Explicit read-only `include_incomplete=true` + exact keys exposes separated
    //    identity phase/blocker vs resource status/version/reason/basis/next_step,
    //    with `identity_completed: false` and `disposal_allowed: false`!
    let uri = format!(
        "/api/control/agent-deletions/resources?deletion_id={del_id}&incarnation={}&include_incomplete=true&execution_root_id=er-http-5602",
        child.incarnation
    );
    let (status, body) = send_json(&tcp_app, "GET", &uri, Some("op-secret-5602"), None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["deletion_id"], del_id);
    assert_eq!(items[0]["incarnation"], child.incarnation);
    assert_eq!(items[0]["execution_root_id"], "er-http-5602");
    assert_eq!(items[0]["identity_completed"], false);
    assert_eq!(items[0]["identity_phase"], "home");
    assert!(items[0]["identity_blocker"].is_string());
    assert_eq!(items[0]["disposal_allowed"], false);
    assert_eq!(items[0]["retryable"], false);
    assert_eq!(items[0]["reason"], "ownership_unproven");
    assert_eq!(
        items[0]["evidence_basis"],
        "occupancy_only_missing_worktree_metadata"
    );

    // 4. Attempting resource disposal (POST retry) before identity completion -> 409 Conflict!
    let (status, _) = send_json(
        &tcp_app,
        "POST",
        "/api/control/agent-deletions/resources",
        Some("op-secret-5602"),
        None,
        Some(json!({
            "deletion_id": del_id,
            "incarnation": child.incarnation,
            "execution_root_id": "er-http-5602",
            "expected_version": items[0]["version"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 5. Complete identity deletion (make Home retryable/due and run to Finalize).
    let (_, mut blocked_job) = host.operator_agent_deletion_status(&agent_id).unwrap();
    let blocked_job = blocked_job.as_mut().unwrap();
    blocked_job.status = AgentDeletionStatus::Pending;
    blocked_job.next_attempt_at = None;
    db.agent_deletions().update(blocked_job).unwrap();
    fixture::execute_deletion_job_for_agent(&host, &agent_id)
        .await
        .unwrap();

    // Wait for post-completion worker to settle `er-http-5602` to retained.
    let settled = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (status, body) = send_json(
                &tcp_app,
                "GET",
                "/api/control/agent-deletions/resources",
                Some("op-secret-5602"),
                None,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let arr = body.as_array().unwrap().clone();
            if arr.len() == 1 && arr[0]["status"] == "retained" {
                return arr;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(settled[0]["identity_completed"], true);
    assert_eq!(settled[0]["identity_status"], "completed");
    assert_eq!(settled[0]["identity_phase"], "finalize");
    assert_eq!(settled[0]["reason"], "ownership_unproven");
    assert_eq!(settled[0]["disposal_allowed"], false);

    // Non-retryable resource disposal attempt returns 409 and does NOT alter identity terminal state!
    let (status, _) = send_json(
        &tcp_app,
        "POST",
        "/api/control/agent-deletions/resources",
        Some("op-secret-5602"),
        None,
        Some(json!({
            "deletion_id": del_id,
            "incarnation": child.incarnation,
            "execution_root_id": "er-http-5602",
            "expected_version": settled[0]["version"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (id_check, job_check) = host.operator_agent_deletion_status(&agent_id).unwrap();
    assert_eq!(id_check.status, AgentRegistryStatus::Deleted);
    assert_eq!(job_check.unwrap().status, AgentDeletionStatus::Completed);

    // 6. Recreate same agent_id (incarnation 2) and delete incarnation 2 so `agent_deletion_jobs`
    //    is replaced — incarnation 1's record & resources MUST remain independently queryable!
    let recreated = host
        .create_public_named_agent(&agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.incarnation, child.incarnation + 1);
    host.begin_public_agent_deletion(&agent_id, false, "operator")
        .await
        .unwrap();
    fixture::execute_deletion_job_for_agent(&host, &agent_id)
        .await
        .unwrap();

    // Durable deletion record by incarnation 1 deletion_id still works without force-delete audit!
    let (status, rec_body) = send_json(
        &tcp_app,
        "GET",
        &format!("/api/control/agent-deletions/{del_id}"),
        Some("op-secret-5602"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rec_body}");
    assert_eq!(rec_body["record"]["deletion_id"], del_id);
    assert_eq!(rec_body["record"]["incarnation"], child.incarnation);
    assert_eq!(rec_body["record"]["status"], "completed");
    assert_eq!(rec_body["record"]["phase"], "finalize");
    assert_eq!(rec_body["record"]["policy_version"], 2);
    assert_eq!(rec_body["record"]["resources"]["retained"], 1);

    // Incarnation 1 resources still queryable by exact key!
    let (status, hist_body) = send_json(
        &tcp_app,
        "GET",
        &format!(
            "/api/control/agent-deletions/resources?deletion_id={del_id}&incarnation={}",
            child.incarnation
        ),
        Some("op-secret-5602"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{hist_body}");
    assert_eq!(hist_body.as_array().unwrap().len(), 1);
    assert_eq!(hist_body[0]["identity_status"], "completed");
    assert_eq!(hist_body[0]["status"], "retained");

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn policy_migration_http_preflight_and_resolve_respects_peer_control_plane() {
    let (_home, host, tcp_app, _) = auth_host_and_apps();
    let db = host.runtime_db();
    let parent_a = host.config().default_agent_id.clone();

    // Peer control-plane matrix: no declaration, caller A, caller B all work with real auth.
    for (idx, caller) in [None, Some(parent_a.as_str()), Some("mig-http-2")]
        .into_iter()
        .enumerate()
    {
        let agent_id = format!("mig-http-{idx}");
        let child = fixture::seed_supervised_ephemeral_child(&host, &parent_a, &agent_id).unwrap();
        let (_, mut job, _) = host
            .begin_public_agent_deletion(&agent_id, false, "operator")
            .await
            .unwrap();
        // Settle via real pipeline up to Workspace then park as v1 pre-handoff.
        let now = Utc::now();
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                rusqlite::params![
                    format!("agent_deletion_cleanup:{agent_id}"),
                    json!({"incarnation": child.incarnation, "settled": true, "purged": false})
                        .to_string(),
                    now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                ],
            )?;
            tx.execute(
                "UPDATE deletion_handoffs SET policy_version = 1 WHERE deletion_id = ?1",
                [&job.deletion_id],
            )?;
            Ok(())
        })
        .unwrap();
        job.phase = AgentDeletionPhase::Workspace;
        job.park_for_attention(
            AgentDeletionFailureKind::TerminalInvariant,
            "v1 parked pre-handoff".into(),
            now,
        );
        db.agent_deletions().update(&job).unwrap();

        let preflight_uri = format!(
            "/api/control/agents/{agent_id}/deletion/migrate-policy-preflight?expected_incarnation={}&deletion_id={}",
            child.incarnation, job.deletion_id
        );
        // Missing auth -> 401
        let (status, _) = send_json(&tcp_app, "GET", &preflight_uri, None, caller, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Authorized but missing required query params -> structured JSON 400 invalid_argument
        let (status, bad_body) = send_json(
            &tcp_app,
            "GET",
            &format!("/api/control/agents/{agent_id}/deletion/migrate-policy-preflight"),
            Some("op-secret-5602"),
            caller,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_body}");
        assert_eq!(bad_body["code"], "invalid_argument", "{bad_body}");

        // Authorized read-only preflight -> 200 OK with confirmation_token
        let (status, pf_body) = send_json(
            &tcp_app,
            "GET",
            &preflight_uri,
            Some("op-secret-5602"),
            caller,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{pf_body}");
        assert_eq!(pf_body["ok"], true);
        assert_eq!(pf_body["preflight"]["eligible"], true);
        assert_eq!(pf_body["preflight"]["current_policy_version"], 1);
        assert_eq!(pf_body["preflight"]["target_policy_version"], 2);
        let token = pf_body["preflight"]["confirmation_token"]
            .as_str()
            .unwrap()
            .to_owned();

        // Wrong token -> 409 Conflict
        let (status, _) = send_json(
            &tcp_app,
            "POST",
            &format!("/api/control/agents/{agent_id}/deletion/resolve"),
            Some("op-secret-5602"),
            caller,
            Some(json!({
                "decision": {
                    "migrate_handoff_policy": {
                        "incarnation": child.incarnation,
                        "deletion_id": job.deletion_id,
                        "expected_from_policy_version": 1,
                        "target_policy_version": 2,
                        "reason": "migrate to v2",
                        "confirmation_token": "wrong-token"
                    }
                }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Valid token -> 200 OK, Pending at Workspace with policy_migration receipt
        let (status, res_body) = send_json(
            &tcp_app,
            "POST",
            &format!("/api/control/agents/{agent_id}/deletion/resolve"),
            Some("op-secret-5602"),
            caller,
            Some(json!({
                "decision": {
                    "migrate_handoff_policy": {
                        "incarnation": child.incarnation,
                        "deletion_id": job.deletion_id,
                        "expected_from_policy_version": 1,
                        "target_policy_version": 2,
                        "reason": "migrate to v2",
                        "confirmation_token": token
                    }
                }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{res_body}");
        assert_eq!(res_body["ok"], true);
        assert_eq!(res_body["job"]["status"], "pending");
        assert_eq!(res_body["job"]["phase"], "workspace");
        assert_eq!(
            res_body["job"]["policy_migration"]["from_policy_version"],
            1
        );
        assert_eq!(res_body["job"]["policy_migration"]["to_policy_version"], 2);
    }

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn irreversible_abandon_and_deletion_repair_http_contracts() {
    let (_home, host, tcp_app, _) = auth_host_and_apps();
    let db = host.runtime_db();
    let parent_a = host.config().default_agent_id.clone();

    // 1. AC2 HTTP mapping: abandon past the irreversible boundary (phase == Home > Index)
    //    returns 409 `irreversible_cleanup_started` and keeps identity in Deleting.
    let irrev_agent = "irrev-abandon-http";
    let _child = fixture::seed_supervised_ephemeral_child(&host, &parent_a, irrev_agent).unwrap();
    let (_, mut irrev_job, _) = host
        .begin_public_agent_deletion(irrev_agent, false, "operator")
        .await
        .unwrap();
    irrev_job.phase = AgentDeletionPhase::Home;
    irrev_job.status = AgentDeletionStatus::Quarantined;
    irrev_job.last_error = Some("home cleanup failed".into());
    db.agent_deletions().update(&irrev_job).unwrap();

    for caller in [None, Some(parent_a.as_str()), Some(irrev_agent)] {
        let (status, body) = send_json(
            &tcp_app,
            "POST",
            &format!("/api/control/agents/{irrev_agent}/deletion/resolve"),
            Some("op-secret-5602"),
            caller,
            Some(json!({ "decision": "abandon" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "irreversible_cleanup_started", "{body}");
        assert_eq!(body["agent_id"], irrev_agent, "{body}");
        assert_eq!(body["deletion_id"], irrev_job.deletion_id, "{body}");
        assert_eq!(body["phase"], "home", "{body}");
    }
    let (after_id, after_job) = host.operator_agent_deletion_status(irrev_agent).unwrap();
    assert_eq!(after_id.status, AgentRegistryStatus::Deleting);
    assert_eq!(after_job.unwrap().status, AgentDeletionStatus::Quarantined);

    // 2. AC4/AC5 HTTP repair contract across peer control-plane matrix
    //    (no declaration, caller A, caller B): auth gate, dry-run inspection,
    //    wrong confirmation token -> 409 stale_repair_evidence, blocked -> 409
    //    deletion_repair_blocked, and valid apply -> 200 OK.
    for (idx, caller) in [None, Some(parent_a.as_str()), Some("repair-http-2")]
        .into_iter()
        .enumerate()
    {
        let agent_id = format!("repair-http-{idx}");
        let mut identity = crate::types::AgentIdentityRecord::new(
            &agent_id,
            crate::types::AgentKind::Child,
            crate::types::AgentVisibility::Private,
            crate::types::AgentOwnership::ParentSupervised,
            crate::types::AgentProfilePreset::PrivateChild,
            Some(parent_a.clone()),
            Some(format!("task:spawn:{agent_id}")),
        );
        identity.durability = Some(crate::types::AgentDurability::Ephemeral);
        identity.incarnation = 2;
        identity.status = AgentRegistryStatus::Active;
        host.append_agent_identity(&identity).unwrap();

        let del_id = format!("del-repair-http-{idx}");
        let job = crate::types::AgentDeletionJob {
            deletion_id: del_id.clone(),
            agent_id: agent_id.clone(),
            mode: crate::types::AgentDeletionMode::Delete,
            status: AgentDeletionStatus::Quarantined,
            phase: AgentDeletionPhase::Archive,
            requested_by: "operator".into(),
            expected_identity_revision: identity.revision,
            cascade_supervised_children: false,
            archive_path: None,
            attempts: 1,
            last_error: Some("stopped".into()),
            failure_kind: None,
            required_input: None,
            abandon_cleanup: None,
            next_attempt_at: None,
            created_at: Utc::now() - chrono::Duration::seconds(10),
            updated_at: Utc::now() - chrono::Duration::seconds(1),
            completed_at: None,
            residue_verified_at: None,
            workspace_resume: None,
            workspace_conflict: None,
            workspace_conflict_resolution: None,
            workspace_conflict_resolutions: Vec::new(),
            workspace_reverify: None,
            policy_migration: None,
            force_delete_audit: None,
            cleanup_deferred: Vec::new(),
            execution_blockers: Vec::new(),
            quarantine: None,
        };
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO agent_deletion_jobs (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json)
                 VALUES (?1, ?2, 'quarantined', 'archive', ?3, ?4, ?5)",
                rusqlite::params![
                    &del_id,
                    &agent_id,
                    job.created_at.to_rfc3339(),
                    job.updated_at.to_rfc3339(),
                    serde_json::to_string(&job)?,
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let repair_uri = format!("/api/control/agents/{agent_id}/deletion/repair");
        // Missing auth -> 401
        let (status, _) = send_json(&tcp_app, "GET", &repair_uri, None, caller, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Authorized GET dry-run -> 200 OK
        let (status, inspect) = send_json(
            &tcp_app,
            "GET",
            &repair_uri,
            Some("op-secret-5602"),
            caller,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{inspect}");
        assert_eq!(inspect["dry_run"], true);
        assert_eq!(inspect["applied"], false);
        assert_eq!(inspect["diagnostic"]["safe_to_repair"], true);
        let token = inspect["diagnostic"]["confirmation_token"]
            .as_str()
            .expect("confirmation token")
            .to_owned();

        // Wrong confirmation token -> 409 stale_repair_evidence
        let (status, bad_tok) = send_json(
            &tcp_app,
            "POST",
            &repair_uri,
            Some("op-secret-5602"),
            caller,
            Some(json!({
                "expected_incarnation": inspect["diagnostic"]["expected_incarnation"],
                "deletion_id": inspect["diagnostic"]["deletion_id"],
                "observed_phase": inspect["diagnostic"]["observed_phase"],
                "identity_revision": inspect["diagnostic"]["identity_revision"],
                "job_revision": inspect["diagnostic"]["job_revision"],
                "evidence_revision": inspect["diagnostic"]["evidence_revision"],
                "evidence_hash": inspect["diagnostic"]["evidence_hash"],
                "confirmation_token": "repair:wrong-token",
                "apply": true
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{bad_tok}");
        assert_eq!(bad_tok["code"], "stale_repair_evidence", "{bad_tok}");

        // Valid evidence + token -> 200 OK applied
        let (status, applied) = send_json(
            &tcp_app,
            "POST",
            &repair_uri,
            Some("op-secret-5602"),
            caller,
            Some(json!({
                "expected_incarnation": inspect["diagnostic"]["expected_incarnation"],
                "deletion_id": inspect["diagnostic"]["deletion_id"],
                "observed_phase": inspect["diagnostic"]["observed_phase"],
                "identity_revision": inspect["diagnostic"]["identity_revision"],
                "job_revision": inspect["diagnostic"]["job_revision"],
                "evidence_revision": inspect["diagnostic"]["evidence_revision"],
                "evidence_hash": inspect["diagnostic"]["evidence_hash"],
                "confirmation_token": token,
                "apply": true
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{applied}");
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["before"]["identity_status"], "active");
        assert_eq!(applied["after"]["identity_status"], "deleting");
    }

    // Blocked target (unsettled workspace handoff) -> 409 deletion_repair_blocked
    let blocked_agent = "repair-http-blocked";
    let mut blocked_id = crate::types::AgentIdentityRecord::new(
        blocked_agent,
        crate::types::AgentKind::Child,
        crate::types::AgentVisibility::Private,
        crate::types::AgentOwnership::ParentSupervised,
        crate::types::AgentProfilePreset::PrivateChild,
        Some(parent_a.clone()),
        Some("task:spawn:repair-http-blocked".into()),
    );
    blocked_id.durability = Some(crate::types::AgentDurability::Ephemeral);
    blocked_id.incarnation = 2;
    blocked_id.status = AgentRegistryStatus::Active;
    host.append_agent_identity(&blocked_id).unwrap();
    let blocked_job = crate::types::AgentDeletionJob {
        deletion_id: "del-repair-http-blocked".into(),
        agent_id: blocked_agent.into(),
        mode: crate::types::AgentDeletionMode::Delete,
        status: AgentDeletionStatus::Quarantined,
        phase: AgentDeletionPhase::Workspace,
        requested_by: "operator".into(),
        expected_identity_revision: blocked_id.revision,
        cascade_supervised_children: false,
        archive_path: None,
        attempts: 1,
        last_error: Some("workspace blocked".into()),
        failure_kind: None,
        required_input: None,
        abandon_cleanup: None,
        next_attempt_at: None,
        created_at: Utc::now() - chrono::Duration::seconds(10),
        updated_at: Utc::now() - chrono::Duration::seconds(1),
        completed_at: None,
        residue_verified_at: None,
        workspace_resume: None,
        workspace_conflict: None,
        workspace_conflict_resolution: None,
        workspace_conflict_resolutions: Vec::new(),
        workspace_reverify: None,
        policy_migration: None,
        force_delete_audit: None,
        cleanup_deferred: Vec::new(),
        execution_blockers: Vec::new(),
        quarantine: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO agent_deletion_jobs (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'quarantined', 'workspace', ?3, ?4, ?5)",
            rusqlite::params![
                &blocked_job.deletion_id,
                blocked_agent,
                blocked_job.created_at.to_rfc3339(),
                blocked_job.updated_at.to_rfc3339(),
                serde_json::to_string(&blocked_job)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();
    let blocked_uri = format!("/api/control/agents/{blocked_agent}/deletion/repair");
    let (status, blocked_inspect) = send_json(
        &tcp_app,
        "GET",
        &blocked_uri,
        Some("op-secret-5602"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{blocked_inspect}");
    let (status, blocked_apply) = send_json(
        &tcp_app,
        "POST",
        &blocked_uri,
        Some("op-secret-5602"),
        None,
        Some(json!({
            "expected_incarnation": blocked_inspect["diagnostic"]["expected_incarnation"],
            "deletion_id": blocked_inspect["diagnostic"]["deletion_id"],
            "observed_phase": blocked_inspect["diagnostic"]["observed_phase"],
            "identity_revision": blocked_inspect["diagnostic"]["identity_revision"],
            "job_revision": blocked_inspect["diagnostic"]["job_revision"],
            "evidence_revision": blocked_inspect["diagnostic"]["evidence_revision"],
            "evidence_hash": blocked_inspect["diagnostic"]["evidence_hash"],
            "confirmation_token": null,
            "apply": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked_apply}");
    assert_eq!(
        blocked_apply["code"], "deletion_repair_blocked",
        "{blocked_apply}"
    );
    assert!(
        blocked_apply["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "workspace_handoff_unsettled"),
        "{blocked_apply}"
    );

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn deletion_list_detail_repair_and_admission_stay_consistent_over_http() {
    let (_home, host, tcp_app, _) = auth_host_and_apps();
    let db = host.runtime_db();
    let parent_a = host.config().default_agent_id.clone();
    let now = Utc::now();

    // 1. Seed a normal parent_cleanup + phase=quiesce + status=needs_attention +
    //    retry_budget_exhausted job after completed post-purge cleanup
    //    (persisting legacy `retry_quarantined` to verify zero-write read parity).
    let pc_agent = "http-pc-quiesce-5835";
    let mut pc_identity = crate::types::AgentIdentityRecord::new(
        pc_agent,
        crate::types::AgentKind::Child,
        crate::types::AgentVisibility::Private,
        crate::types::AgentOwnership::ParentSupervised,
        crate::types::AgentProfilePreset::PrivateChild,
        Some(parent_a.clone()),
        Some(format!("task:spawn:{pc_agent}")),
    );
    pc_identity.durability = Some(crate::types::AgentDurability::Ephemeral);
    pc_identity.incarnation = 2;
    pc_identity.status = AgentRegistryStatus::Deleting;
    host.append_agent_identity(&pc_identity).unwrap();
    let pc_del_id = "del-http-pc-quiesce-5835".to_owned();
    let pc_job = crate::types::AgentDeletionJob {
        deletion_id: pc_del_id.clone(),
        agent_id: pc_agent.into(),
        mode: crate::types::AgentDeletionMode::ParentCleanup,
        status: AgentDeletionStatus::NeedsAttention,
        phase: AgentDeletionPhase::Quiesce,
        requested_by: format!("agent:{parent_a}"),
        expected_identity_revision: pc_identity.revision,
        cascade_supervised_children: false,
        archive_path: None,
        attempts: 52,
        last_error: Some("agent_cleanup_blocked: unknown_runtime_state".into()),
        failure_kind: Some(crate::types::AgentDeletionFailureKind::RetryBudgetExhausted),
        required_input: Some(crate::types::AgentDeletionRequiredInput::RetryQuarantined),
        abandon_cleanup: None,
        next_attempt_at: None,
        created_at: now - chrono::Duration::seconds(30),
        updated_at: now - chrono::Duration::seconds(1),
        completed_at: None,
        residue_verified_at: None,
        workspace_resume: None,
        workspace_conflict: None,
        workspace_conflict_resolution: None,
        workspace_conflict_resolutions: Vec::new(),
        workspace_reverify: None,
        policy_migration: None,
        force_delete_audit: None,
        cleanup_deferred: Vec::new(),
        execution_blockers: Vec::new(),
        quarantine: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_episode_continuity WHERE agent_id = ?1",
            [pc_agent],
        )?;
        tx.execute(
            "DELETE FROM episode_continuity_seeds WHERE agent_id = ?1",
            [pc_agent],
        )?;
        tx.execute(
            "INSERT INTO agent_deletion_jobs (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'needs_attention', 'quiesce', ?3, ?4, ?5)",
            rusqlite::params![
                &pc_del_id,
                pc_agent,
                pc_job.created_at.to_rfc3339(),
                pc_job.updated_at.to_rfc3339(),
                serde_json::to_string(&pc_job)?,
            ],
        )?;
        tx.execute(
            "INSERT INTO deletion_handoffs (
                deletion_id, agent_id, incarnation, policy_version, handed_off_at,
                identity_status, identity_phase
             ) VALUES (?1, ?2, ?3, 2, ?4, 'needs_attention', 'quiesce')",
            rusqlite::params![&pc_del_id, pc_agent, pc_identity.incarnation, now.to_rfc3339()],
        )?;
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![
                format!("agent_deletion_cleanup:{pc_agent}"),
                json!({
                    "incarnation": pc_identity.incarnation,
                    "settled": true,
                    "purged": true,
                    "purge_started": false
                })
                .to_string(),
                now.to_rfc3339(),
            ],
        )?;
        Ok(())
    })
    .unwrap();

    // 2. Seed a Deleted + cleanup_repair + Finalize missing-proof job.
    let del_agent = "http-deleted-finalize-5835";
    let mut del_identity =
        fixture::seed_supervised_ephemeral_child(&host, &parent_a, del_agent).unwrap();
    del_identity.status = AgentRegistryStatus::Deleted;
    del_identity.deleted_at = Some(now);
    del_identity.revision = del_identity.revision.saturating_add(1);
    host.append_agent_identity(&del_identity).unwrap();
    let del_job_id = "del-http-deleted-finalize-5835";
    let del_job = crate::types::AgentDeletionJob {
        deletion_id: del_job_id.into(),
        agent_id: del_agent.into(),
        mode: crate::types::AgentDeletionMode::CleanupRepair,
        status: AgentDeletionStatus::NeedsAttention,
        phase: AgentDeletionPhase::Finalize,
        requested_by: "legacy_residue_scanner".into(),
        expected_identity_revision: del_identity.revision,
        cascade_supervised_children: false,
        archive_path: None,
        attempts: 1,
        last_error: Some("private history cleanup proof is missing".into()),
        failure_kind: Some(crate::types::AgentDeletionFailureKind::TerminalInvariant),
        required_input: Some(crate::types::AgentDeletionRequiredInput::RepairReconcile),
        abandon_cleanup: None,
        next_attempt_at: None,
        created_at: now - chrono::Duration::seconds(30),
        updated_at: now - chrono::Duration::seconds(1),
        completed_at: None,
        residue_verified_at: None,
        workspace_resume: None,
        workspace_conflict: None,
        workspace_conflict_resolution: None,
        workspace_conflict_resolutions: Vec::new(),
        workspace_reverify: None,
        policy_migration: None,
        force_delete_audit: None,
        cleanup_deferred: Vec::new(),
        execution_blockers: Vec::new(),
        quarantine: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO agent_deletion_jobs (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'needs_attention', 'finalize', ?3, ?4, ?5)",
            rusqlite::params![
                del_job_id,
                del_agent,
                del_job.created_at.to_rfc3339(),
                del_job.updated_at.to_rfc3339(),
                serde_json::to_string(&del_job)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();

    // Check list + single-record detail + repair dry-run parity across peer caller matrix
    // (no declaration, caller A, caller B).
    for caller in [None, Some(parent_a.as_str()), Some(pc_agent)] {
        let (status, list_body) = send_json(
            &tcp_app,
            "GET",
            "/api/control/agent-deletions?status=needs_attention",
            Some("op-secret-5602"),
            caller,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{list_body}");
        let deletions = list_body["deletions"].as_array().expect("deletions array");
        let pc_listed = deletions
            .iter()
            .find(|item| item["deletion_id"] == pc_del_id)
            .expect("pc job in list");
        assert_eq!(
            pc_listed["required_input"], "repair_reconcile",
            "{pc_listed}"
        );
        let del_listed = deletions
            .iter()
            .find(|item| item["deletion_id"] == del_job_id)
            .expect("deleted finalize job in list");
        assert_eq!(
            del_listed["required_input"], "manual_intervention",
            "{del_listed}"
        );

        let (status, pc_detail) = send_json(
            &tcp_app,
            "GET",
            &format!("/api/control/agent-deletions/{pc_del_id}"),
            Some("op-secret-5602"),
            caller,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{pc_detail}");
        assert_eq!(
            pc_detail["record"]["job"]["required_input"], "repair_reconcile",
            "{pc_detail}"
        );

        let (status, del_detail) = send_json(
            &tcp_app,
            "GET",
            &format!("/api/control/agent-deletions/{del_job_id}"),
            Some("op-secret-5602"),
            caller,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{del_detail}");
        assert_eq!(
            del_detail["record"]["job"]["required_input"], "manual_intervention",
            "{del_detail}"
        );

        let (status, del_repair_inspect) = send_json(
            &tcp_app,
            "GET",
            &format!("/api/control/agents/{del_agent}/deletion/repair"),
            Some("op-secret-5602"),
            caller,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{del_repair_inspect}");
        assert_eq!(del_repair_inspect["diagnostic"]["safe_to_repair"], false);
        assert_eq!(
            del_repair_inspect["diagnostic"]["next_action"],
            "manual_intervention"
        );
        let blockers = del_repair_inspect["diagnostic"]["blockers"]
            .as_array()
            .expect("blockers array");
        assert!(blockers.iter().any(|v| v == "identity_already_deleted"));
        assert!(blockers
            .iter()
            .any(|v| v == "private_history_cleanup_proof_missing"));
    }

    // Control plane rejects retry_quarantined on parent_cleanup, and accepts repair apply.
    let (status, rq_err) = send_json(
        &tcp_app,
        "POST",
        &format!("/api/control/agents/{pc_agent}/deletion/resolve"),
        Some("op-secret-5602"),
        None,
        Some(json!({
            "decision": {
                "retry_quarantined": {
                    "incarnation": pc_identity.incarnation,
                    "deletion_id": pc_del_id
                }
            }
        })),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::OK,
        "retry_quarantined must be rejected: {rq_err}"
    );

    let (status, pc_inspect) = send_json(
        &tcp_app,
        "GET",
        &format!("/api/control/agents/{pc_agent}/deletion/repair"),
        Some("op-secret-5602"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pc_inspect}");
    assert_eq!(pc_inspect["diagnostic"]["safe_to_repair"], true);
    assert_eq!(pc_inspect["diagnostic"]["next_action"], "repair_reconcile");
    let (status, pc_applied) = send_json(
        &tcp_app,
        "POST",
        &format!("/api/control/agents/{pc_agent}/deletion/repair"),
        Some("op-secret-5602"),
        None,
        Some(json!({
            "expected_incarnation": pc_inspect["diagnostic"]["expected_incarnation"],
            "deletion_id": pc_inspect["diagnostic"]["deletion_id"],
            "observed_phase": pc_inspect["diagnostic"]["observed_phase"],
            "identity_revision": pc_inspect["diagnostic"]["identity_revision"],
            "job_revision": pc_inspect["diagnostic"]["job_revision"],
            "evidence_revision": pc_inspect["diagnostic"]["evidence_revision"],
            "evidence_hash": pc_inspect["diagnostic"]["evidence_hash"],
            "confirmation_token": pc_inspect["diagnostic"]["confirmation_token"],
            "apply": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pc_applied}");
    assert_eq!(pc_applied["applied"], true);
    assert_eq!(pc_applied["after"]["deletion_status"], "pending");

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn http_deleted_cleanup_repair_previews_and_purges_lifecycle_audits() {
    let (_home, host, tcp_app, _local_app) = auth_host_and_apps();
    let db = host.runtime_db();
    let target = "http-sealed-6047";

    // Create and cleanly delete once so canonical relations, retired reservation,
    // and tombstone exist, then seed the isomorphic #6047 stalled state.
    host.spawn_daemon_deletion_coordinator();
    let _created = host
        .create_public_named_agent(target, None, None, None)
        .await
        .unwrap();
    let (_, _, _) = host
        .begin_public_agent_deletion(target, false, "operator")
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Ok((_, Some(j))) = host.operator_agent_deletion_status(target) {
                if j.status == AgentDeletionStatus::Completed {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let now = Utc::now();
    let mut tombstone = host.agent_identity_record(target).unwrap().unwrap();
    tombstone.incarnation = 2;
    tombstone.revision = 5;
    let mut job = db
        .agent_deletions()
        .latest_for_agent(target)
        .unwrap()
        .unwrap();
    job.deletion_id = "agentdel_http_6047".into();
    job.mode = crate::types::AgentDeletionMode::CleanupRepair;
    job.expected_identity_revision = 5;
    job.status = AgentDeletionStatus::NeedsAttention;
    job.phase = AgentDeletionPhase::Finalize;
    job.completed_at = Some(now - chrono::Duration::days(2));
    job.required_input = Some(crate::types::AgentDeletionRequiredInput::RepairReconcile);
    job.last_error = Some("private history cleanup proof is missing".into());

    db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_identities SET payload_json = ?2 WHERE agent_id = ?1",
            rusqlite::params![target, serde_json::to_string(&tombstone)?],
        )?;
        tx.execute("DELETE FROM agent_deletion_jobs WHERE agent_id = ?1", [target])?;
        tx.execute(
            "INSERT INTO agent_deletion_jobs
               (deletion_id, agent_id, status, phase, created_at, updated_at, completed_at, payload_json)
             VALUES (?1, ?2, 'needs_attention', 'finalize', ?3, ?3, ?4, ?5)",
            rusqlite::params![
                &job.deletion_id,
                target,
                job.created_at.to_rfc3339(),
                job.completed_at.unwrap().to_rfc3339(),
                serde_json::to_string(&job)?,
            ],
        )?;
        tx.execute(
            "DELETE FROM runtime_metadata WHERE key = ?1",
            [format!("agent_deletion_cleanup:{target}")],
        )?;
        tx.execute(
            "INSERT INTO agent_brief_read_cursors
               (principal_id, visibility_scope_id, agent_id, event_log_epoch,
                read_through_event_seq, revision, updated_at)
             VALUES ('operator', 'private', ?1, 'epoch-http', 3, 1, '2026-10-22T04:07:00Z')",
            [target],
        )?;
        tx.execute(
            "INSERT INTO audit_events
               (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
             VALUES
               ('http_evt_q1', 1, ?1, 'deletion_quiesce', '2026-10-22T04:07:03.538Z',
                '{\"secret\":\"HTTP_QUIESCE_SECRET_1\"}', NULL),
               ('http_evt_rec', 2, ?1, 'agent_recreated', '2026-10-22T04:07:08.793Z',
                '{\"incarnation\":2,\"secret\":\"HTTP_RECREATED_SECRET\"}', 2),
               ('http_evt_q2', 3, ?1, 'deletion_quiesce', '2026-10-24T01:55:34.727Z',
                '{\"secret\":\"HTTP_QUIESCE_SECRET_2\"}', NULL),
               ('http_evt_other', 1, 'other-http-agent', 'deletion_quiesce', '2026-10-24T01:55:34.727Z',
                '{\"agent_id\":\"other-http-agent\"}', NULL)",
            [target],
        )?;
        Ok(())
    })
    .unwrap();

    let uri = format!("/api/control/agents/{target}/deletion/repair");

    // 1. GET read-only preview returns both audit counts and irreversibility notice with zero writes.
    let (status, preview) =
        send_json(&tcp_app, "GET", &uri, Some("op-secret-5602"), None, None).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["diagnostic"]["safe_to_repair"], true);
    assert_eq!(
        preview["diagnostic"]["next_action"],
        "finish_deleted_cleanup"
    );
    assert_eq!(
        preview["diagnostic"]["sealed_id_cleanup"]["read_cursors"],
        1
    );
    assert_eq!(
        preview["diagnostic"]["sealed_id_cleanup"]["deletion_quiesce_audits"],
        2
    );
    assert_eq!(
        preview["diagnostic"]["sealed_id_cleanup"]["agent_recreated_audits"],
        1
    );
    assert_eq!(
        preview["diagnostic"]["sealed_id_cleanup"]["irreversible_audit_erasure"],
        true
    );
    assert!(
        preview["diagnostic"]["sealed_id_cleanup"]["audit_erasure_notice"]
            .as_str()
            .is_some_and(|s| s.contains("cannot be recovered"))
    );
    let preview_str = preview.to_string();
    assert!(!preview_str.contains("HTTP_QUIESCE_SECRET_1"));
    assert!(!preview_str.contains("HTTP_RECREATED_SECRET"));
    assert!(!preview_str.contains("HTTP_QUIESCE_SECRET_2"));

    // 2. POST with wrong confirmation token returns 409 Conflict without deleting any rows.
    let mut apply_body = json!({
        "expected_incarnation": preview["diagnostic"]["expected_incarnation"],
        "deletion_id": preview["diagnostic"]["deletion_id"],
        "observed_phase": preview["diagnostic"]["observed_phase"],
        "identity_revision": preview["diagnostic"]["identity_revision"],
        "job_revision": preview["diagnostic"]["job_revision"],
        "evidence_revision": preview["diagnostic"]["evidence_revision"],
        "evidence_hash": preview["diagnostic"]["evidence_hash"],
        "confirmation_token": format!("deleted_cleanup_repair:{}", "0".repeat(64)),
        "apply": true
    });
    let (bad_status, _bad_resp) = send_json(
        &tcp_app,
        "POST",
        &uri,
        Some("op-secret-5602"),
        None,
        Some(apply_body.clone()),
    )
    .await;
    assert_eq!(bad_status, StatusCode::CONFLICT);
    let target_rows_before: i64 = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
            [target],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(target_rows_before, 3);

    // 3. POST with matching confirmation token converges the job, clears target private audits,
    //    is idempotent on replay, and unblocks HTTP same-ID agent creation.
    apply_body["confirmation_token"] = preview["diagnostic"]["confirmation_token"].clone();
    let (ok_status, applied) = send_json(
        &tcp_app,
        "POST",
        &uri,
        Some("op-secret-5602"),
        None,
        Some(apply_body.clone()),
    )
    .await;
    assert_eq!(ok_status, StatusCode::OK, "{applied}");
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["idempotent"], false);
    assert_eq!(applied["after"]["deletion_status"], "completed");
    let applied_str = applied.to_string();
    assert!(!applied_str.contains("HTTP_QUIESCE_SECRET_1"));
    assert!(!applied_str.contains("HTTP_RECREATED_SECRET"));

    let (replay_status, replay) = send_json(
        &tcp_app,
        "POST",
        &uri,
        Some("op-secret-5602"),
        None,
        Some(apply_body.clone()),
    )
    .await;
    assert_eq!(replay_status, StatusCode::OK, "{replay}");
    assert_eq!(replay["applied"], true);
    assert_eq!(replay["idempotent"], true);

    let (other_rows, target_rows): (i64, i64) = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM audit_events WHERE agent_id = 'other-http-agent'),
                (SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1)",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(other_rows, 1);
    assert_eq!(target_rows, 0);

    let (create_status, created_resp) = send_json(
        &tcp_app,
        "POST",
        &format!("/api/control/agents/{target}/create"),
        Some("op-secret-5602"),
        None,
        Some(json!({})),
    )
    .await;
    assert!(
        matches!(create_status, StatusCode::OK | StatusCode::ACCEPTED),
        "status={create_status} body={created_resp}"
    );
    assert_eq!(created_resp["identity"]["incarnation"], 3, "{created_resp}");

    let (stale_after_recreate, _) = send_json(
        &tcp_app,
        "POST",
        &uri,
        Some("op-secret-5602"),
        None,
        Some(apply_body),
    )
    .await;
    assert_eq!(stale_after_recreate, StatusCode::CONFLICT);

    host.shutdown().await.unwrap();
}

async fn send_json_with_request_id(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let builder = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let request_id = resp
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, request_id, json)
}

#[tokio::test]
async fn public_delete_http_attribution_distinguishes_pre_tx_rollback_post_accept_poll_and_concurrent_errors(
) {
    use crate::host::{DeletionCoordinatorPhaseHook, PublicDeletionTestHook};
    use std::sync::Arc;

    let (_home, host) = test_host();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let target = "reborn-http-attr";
    let other_coord = "unrelated-coord-agent";
    host.create_named_agent(target, None).await.unwrap();
    host.create_named_agent(other_coord, None).await.unwrap();

    // 1. Pre-admission failure (identity_admission): not_accepted, no job created.
    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(target).with_before_operator_surface_fault(|| {
            anyhow::anyhow!(
                "SELECT * FROM agent_canonical_relations WHERE db='/secret/pre.db' Bearer sk-pre"
            )
        }),
    )));
    let (status, req_pre, pre_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{pre_body}");
    assert!(req_pre.as_deref().is_some_and(|id| id.starts_with("req_")));
    assert_eq!(
        pre_body["context"]["deletion_stage"],
        json!("identity_admission")
    );
    assert_eq!(
        pre_body["context"]["operation"],
        json!("agent_deletion.check_operator_surface")
    );
    assert_eq!(
        pre_body["context"]["deletion_accepted"],
        json!("not_accepted")
    );
    assert_eq!(pre_body["context"]["sqlite_code_status"], json!("missing"));
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(target)
        .unwrap()
        .is_none());

    // 2. In-transaction rolled-back callback failure (non-SQLite & SQLite generic code):
    //    confirmed rollback creates NO job and keeps identity Active at incarnation 1.
    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(target).with_in_job_transaction_callback_fault(|| {
            anyhow::anyhow!("callback rejected /secret/tx.db Authorization: Bearer sk-tx")
        }),
    )));
    let (status, req_tx, tx_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{tx_body}");
    assert_ne!(req_tx, req_pre);
    assert_eq!(tx_body["code"], json!("runtime_db_error"));
    assert_eq!(
        tx_body["context"]["deletion_stage"],
        json!("job_transaction")
    );
    assert_eq!(
        tx_body["context"]["operation"],
        json!("agent_deletion.job_transaction")
    );
    assert_eq!(tx_body["context"]["phase"], json!("callback"));
    assert_eq!(
        tx_body["context"]["deletion_accepted"],
        json!("not_accepted")
    );
    assert_eq!(
        tx_body["context"]["persistence_certainty"],
        json!("definitely_not_committed")
    );
    assert_eq!(tx_body["context"]["sqlite_code_status"], json!("missing"));
    assert_eq!(
        tx_body["context"]["error_category"],
        json!("transaction_callback_non_sqlite")
    );
    let serialized_tx = tx_body.to_string();
    for forbidden in ["SELECT", "/secret", "Bearer", "sk-tx", "sk-pre"] {
        assert!(!serialized_tx.contains(forbidden), "{serialized_tx}");
    }
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(target)
        .unwrap()
        .is_none());
    assert_eq!(
        host.agent_identity_record(target).unwrap().unwrap().status,
        AgentRegistryStatus::Active
    );

    // 3. Unrelated background coordinator failure + post-acceptance response failure on submit:
    //    pause target's coordinator at Workspace while failing `other_coord` in coordinator,
    //    and fail `target`'s response read_after_submit once with a non-SQLite generic error.
    let _ = host
        .begin_public_agent_deletion(other_coord, false, "test")
        .await
        .unwrap();
    host.set_deletion_coordinator_phase_hook(Some(
        DeletionCoordinatorPhaseHook::fail_once_at_phase(
            other_coord,
            AgentDeletionPhase::Quiesce,
            || anyhow::anyhow!("unrelated background coordinator failure"),
        ),
    ));
    assert!(fixture::execute_deletion_job_for_agent(&host, other_coord)
        .await
        .is_err());

    let pause_target =
        DeletionCoordinatorPhaseHook::pause_at_phase(target, AgentDeletionPhase::Workspace);
    host.set_deletion_coordinator_phase_hook(Some(pause_target.clone()));
    host.spawn_daemon_deletion_coordinator();

    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(target).with_before_response_resource_counts_fault(
            || anyhow::anyhow!("non-sqlite read_after_submit failure /secret/read.db"),
        ),
    )));
    let (status, req_submit, submit_err_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{submit_err_body}"
    );
    assert_eq!(
        submit_err_body["context"]["actor"],
        json!("control_request")
    );
    assert_eq!(submit_err_body["context"]["agent_id"], json!(target));
    assert_eq!(
        submit_err_body["context"]["deletion_stage"],
        json!("read_after_submit")
    );
    assert_eq!(
        submit_err_body["context"]["operation"],
        json!("deletion_response.resource_counts")
    );
    assert_eq!(
        submit_err_body["context"]["phase"],
        json!("read_after_submit")
    );
    assert_eq!(
        submit_err_body["context"]["deletion_accepted"],
        json!("accepted")
    );
    assert_eq!(
        submit_err_body["context"]["deletion_job_created"],
        json!("true")
    );
    assert_eq!(
        submit_err_body["context"]["persistence_certainty"],
        json!("unknown")
    );
    assert_eq!(
        submit_err_body["context"]["sqlite_code_status"],
        json!("missing")
    );
    let admitted_deletion_id = submit_err_body["context"]["deletion_id"]
        .as_str()
        .expect("accepted deletion must report deletion_id")
        .to_owned();

    // Wait until background coordinator reaches Workspace on that exact admitted job.
    tokio::time::timeout(Duration::from_secs(5), pause_target.wait_reached())
        .await
        .expect("coordinator must reach Workspace gate");

    // 4. Poll[1] failure with a non-lock generic SQLite error (SQLITE_ERROR = 1):
    //    preserves numeric codes, reports deletion_accepted=accepted & deletion_job_created=false,
    //    and does NOT duplicate the deletion job.
    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(target).with_before_response_resource_counts_fault(
            || {
                anyhow::Error::new(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::Unknown,
                        extended_code: rusqlite::ffi::SQLITE_ERROR,
                    },
                    Some("SELECT * FROM deletion_resources -- /secret/poll.db".into()),
                ))
            },
        ),
    )));
    let (poll_err_status, req_poll1, poll_err_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        poll_err_status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{poll_err_body}"
    );
    assert_ne!(req_poll1, req_submit);
    assert_eq!(poll_err_body["code"], json!("runtime_db_error"));
    assert_eq!(
        poll_err_body["context"]["deletion_accepted"],
        json!("accepted")
    );
    assert_eq!(
        poll_err_body["context"]["deletion_id"],
        json!(admitted_deletion_id)
    );
    assert_eq!(
        poll_err_body["context"]["deletion_job_created"],
        json!("false")
    );
    assert_eq!(poll_err_body["context"]["sqlite_code"], json!("1"));
    assert_eq!(poll_err_body["context"]["sqlite_extended_code"], json!("1"));
    assert_eq!(
        poll_err_body["context"]["sqlite_code_status"],
        json!("present")
    );
    assert_eq!(
        poll_err_body["context"]["error_category"],
        json!("sqlite_failure")
    );
    assert!(!poll_err_body.to_string().contains("/secret/poll.db"));

    // 4b. Failed idempotent polls at `identity_admission` AND inside `job_transaction`
    //     (confirmed rollback) AFTER `submit` already accepted `admitted_deletion_id` MUST
    //     preserve `deletion_accepted=accepted` and `deletion_id=admitted_deletion_id`
    //     separately from each failed poll attempt's own `persistence_certainty`.
    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(target).with_before_operator_surface_fault(|| {
            anyhow::anyhow!(
                "SELECT * FROM agent_canonical_relations WHERE db='/secret/poll_pre.db'"
            )
        }),
    )));
    let (poll_pre_status, _, poll_pre_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        poll_pre_status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{poll_pre_body}"
    );
    assert_eq!(
        poll_pre_body["context"]["deletion_stage"],
        json!("identity_admission")
    );
    assert_eq!(
        poll_pre_body["context"]["deletion_accepted"],
        json!("accepted")
    );
    assert_eq!(
        poll_pre_body["context"]["deletion_id"],
        json!(admitted_deletion_id)
    );
    assert_eq!(
        poll_pre_body["context"]["deletion_job_created"],
        json!("false")
    );
    assert_eq!(
        poll_pre_body["context"]["persistence_certainty"],
        json!("unknown")
    );
    assert!(!poll_pre_body.to_string().contains("/secret/poll_pre.db"));

    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(target).with_in_job_transaction_callback_fault(|| {
            anyhow::anyhow!("poll tx callback rollback /secret/poll_tx.db")
        }),
    )));
    let (poll_tx_status, _, poll_tx_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        poll_tx_status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{poll_tx_body}"
    );
    assert_eq!(
        poll_tx_body["context"]["deletion_stage"],
        json!("job_transaction")
    );
    assert_eq!(
        poll_tx_body["context"]["deletion_accepted"],
        json!("accepted")
    );
    assert_eq!(
        poll_tx_body["context"]["deletion_id"],
        json!(admitted_deletion_id)
    );
    assert_eq!(
        poll_tx_body["context"]["deletion_job_created"],
        json!("false")
    );
    assert_eq!(
        poll_tx_body["context"]["persistence_certainty"],
        json!("definitely_not_committed")
    );
    assert!(!poll_tx_body.to_string().contains("/secret/poll_tx.db"));

    // Before releasing coordinator, verify a healthy poll observes the EXACT same in-flight
    // deletion_id with `created=false` (neither the post-acceptance submit error nor the poll[1]
    // error duplicated the deletion job).
    host.set_public_deletion_test_hook(None);
    let (inflight_poll_status, _, inflight_poll_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(inflight_poll_status, StatusCode::OK, "{inflight_poll_body}");
    assert_eq!(inflight_poll_body["created"], json!(false));
    assert_eq!(
        inflight_poll_body["job"]["deletion_id"],
        json!(admitted_deletion_id)
    );

    // Release coordinator and verify `admitted_deletion_id` completes, polling converges to
    // `job.status=completed` + `identity.status=deleted`, and same-name recreation advances
    // incarnation from 1 to 2.
    host.set_deletion_coordinator_phase_hook(None);
    pause_target.release();

    let (completed_identity, completed_job) =
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (identity, job) = host.operator_agent_deletion_status(target).unwrap();
                if let Some(job) = job {
                    assert_eq!(job.deletion_id, admitted_deletion_id);
                    if job.status == AgentDeletionStatus::Completed {
                        break (identity, job);
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("original admitted deletion_id must reach completed");
    assert_eq!(completed_identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(completed_job.deletion_id, admitted_deletion_id);

    let completed_poll = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (poll_status, _, body) = send_json_with_request_id(
                &app,
                "DELETE",
                &format!("/api/control/agents/{target}"),
                Some(json!({})),
            )
            .await;
            assert_eq!(poll_status, StatusCode::OK, "{body}");
            if body["job"]["status"] == json!("completed") {
                break body;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("subsequent delete poll must converge to completed + deleted");
    assert_eq!(completed_poll["identity"]["status"], json!("deleted"));

    let recreated = host
        .create_public_named_agent(target, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.status, AgentRegistryStatus::Active);
    assert_eq!(recreated.identity.incarnation, 2);

    // 5. Post-commit publication vs reconciliation boundary (`post_commit_sync`) and
    //    runtime drain (`post_commit_runtime_drain`):
    //    - A publication failure recovered by `reconcile_external_mutations` stays 200 OK.
    //    - A failure at the real reconciliation boundary reports `post_commit_sync` +
    //      `deletion_accepted=accepted` without duplicating jobs.
    let recovered_pub_target = "reborn-recovered-publish";
    host.create_named_agent(recovered_pub_target, None)
        .await
        .unwrap();
    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(recovered_pub_target).with_after_job_commit_sync_fault(
            || anyhow::anyhow!("transient publication error recovered by reconcile"),
        ),
    )));
    let (recovered_status, _, recovered_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{recovered_pub_target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(recovered_status, StatusCode::OK, "{recovered_body}");
    assert_eq!(recovered_body["created"], json!(true));
    assert_eq!(recovered_body["job"]["status"], json!("pending"));

    let sync_target = "reborn-post-commit-sync";
    host.create_named_agent(sync_target, None).await.unwrap();
    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(sync_target)
            .with_after_job_commit_sync_fault(|| {
                anyhow::anyhow!("publication error entering reconciliation")
            })
            .with_reconcile_metadata_fault(|| {
                anyhow::anyhow!("reconcile failed /secret/reconcile.db Bearer sk-reconcile")
            }),
    )));
    let (sync_status, _, sync_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{sync_target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        sync_status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{sync_body}"
    );
    assert_eq!(
        sync_body["context"]["deletion_stage"],
        json!("post_commit_sync")
    );
    assert_eq!(
        sync_body["context"]["operation"],
        json!("agent_deletion.reconcile_metadata")
    );
    assert_eq!(sync_body["context"]["deletion_accepted"], json!("accepted"));
    assert!(!sync_body.to_string().contains("/secret/reconcile.db"));
    assert!(!sync_body.to_string().contains("sk-reconcile"));
    let sync_del_id = sync_body["context"]["deletion_id"]
        .as_str()
        .unwrap()
        .to_owned();

    host.set_public_deletion_test_hook(Some(Arc::new(
        PublicDeletionTestHook::for_agent(sync_target)
            .with_before_runtime_drain_fault(|| anyhow::anyhow!("drain failed /secret/drain.db")),
    )));
    let (drain_status, _, drain_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{sync_target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        drain_status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{drain_body}"
    );
    assert_eq!(
        drain_body["context"]["deletion_stage"],
        json!("post_commit_runtime_drain")
    );
    assert_eq!(
        drain_body["context"]["operation"],
        json!("agent_deletion.drain_retired_runtime")
    );
    assert_eq!(
        drain_body["context"]["deletion_accepted"],
        json!("accepted")
    );
    assert_eq!(drain_body["context"]["deletion_id"], json!(sync_del_id));
    assert_eq!(
        drain_body["context"]["deletion_job_created"],
        json!("false")
    );
    assert!(!drain_body.to_string().contains("/secret/drain.db"));
    host.set_public_deletion_test_hook(None);

    // 6. Lost completion receipt vs registration rejection:
    //    - If the spawned mutation worker exits abnormally AFTER committing the deletion job
    //      (simulated via existing post-commit publish & drain hooks), the receiver lost its
    //      completion receipt and MUST report `deletion_accepted=unknown` and `deletion_stage=unknown`
    //      (never `not_accepted`) while the committed job already exists in RuntimeDb.
    //    - Once runtime admission is closed (`host.shutdown()`), registration itself is rejected
    //      before spawning any worker, preserving `identity_admission` + `not_accepted`.
    for (lost_target, use_drain_hook) in [
        ("reborn-lost-receipt-publish", false),
        ("reborn-lost-receipt-drain", true),
    ] {
        host.create_named_agent(lost_target, None).await.unwrap();
        let hook = if use_drain_hook {
            PublicDeletionTestHook::for_agent(lost_target).with_before_runtime_drain_fault(|| {
                panic!("simulated post-commit worker exit at drain /secret/worker_drain.db")
            })
        } else {
            PublicDeletionTestHook::for_agent(lost_target).with_after_job_commit_sync_fault(|| {
                panic!("simulated post-commit worker exit at publish /secret/worker_publish.db")
            })
        };
        host.set_public_deletion_test_hook(Some(Arc::new(hook)));
        let (lost_status, _, lost_body) = send_json_with_request_id(
            &app,
            "DELETE",
            &format!("/api/control/agents/{lost_target}"),
            Some(json!({})),
        )
        .await;
        assert_eq!(
            lost_status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{lost_body}"
        );
        let persisted_job = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(lost_target)
            .unwrap()
            .expect("deletion job was already committed before worker exited");
        assert_ne!(
            lost_body["context"]["deletion_accepted"],
            json!("not_accepted"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["deletion_accepted"],
            json!("unknown"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["deletion_stage"],
            json!("unknown"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["stage"],
            json!("unknown"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["phase"],
            json!("unknown"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["commit_state"],
            json!("unknown"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["persistence_certainty"],
            json!("unknown"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["operation"],
            json!("agent_deletion.await_mutation_worker"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["error_category"],
            json!("mutation_worker_stopped"),
            "{lost_body}"
        );
        assert_eq!(
            lost_body["context"]["sqlite_code_status"],
            json!("missing"),
            "{lost_body}"
        );
        let serialized_lost = lost_body.to_string();
        assert!(!serialized_lost.contains("/secret/"), "{serialized_lost}");

        // Subsequent poll automatically reconciles and observes the same committed job
        // without creating a duplicate job (and prunes the exited JoinHandle).
        host.set_public_deletion_test_hook(None);
        let (recheck_status, _, recheck_body) = send_json_with_request_id(
            &app,
            "DELETE",
            &format!("/api/control/agents/{lost_target}"),
            Some(json!({})),
        )
        .await;
        assert_eq!(recheck_status, StatusCode::OK, "{recheck_body}");
        if recheck_body["job"]["mode"] == json!("delete") {
            assert_eq!(recheck_body["created"], json!(false), "{recheck_body}");
            assert_eq!(
                recheck_body["job"]["deletion_id"],
                json!(persisted_job.deletion_id),
                "{recheck_body}"
            );
        }
    }

    let reg_closed_target = "reborn-reg-closed";
    host.create_named_agent(reg_closed_target, None)
        .await
        .unwrap();
    host.shutdown().await.unwrap();

    let (reg_status, _, reg_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{reg_closed_target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(reg_status, StatusCode::INTERNAL_SERVER_ERROR, "{reg_body}");
    assert_eq!(
        reg_body["context"]["deletion_stage"],
        json!("identity_admission"),
        "{reg_body}"
    );
    assert_eq!(
        reg_body["context"]["stage"],
        json!("identity_admission"),
        "{reg_body}"
    );
    assert_eq!(
        reg_body["context"]["operation"],
        json!("agent_deletion.mutation_admission"),
        "{reg_body}"
    );
    assert_eq!(
        reg_body["context"]["phase"],
        json!("admission"),
        "{reg_body}"
    );
    assert_eq!(
        reg_body["context"]["deletion_accepted"],
        json!("not_accepted"),
        "{reg_body}"
    );
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(reg_closed_target)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn public_delete_active_turn_interleaving_explains_http_500_runtime_db_error_signature() {
    use crate::provider::{AgentProvider, ModelBlock, ProviderTurnRequest, ProviderTurnResponse};
    use async_trait::async_trait;
    use std::sync::Arc;
    use tokio::sync::Notify;

    struct HoldTurnProvider {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl AgentProvider for HoldTurnProvider {
        async fn complete_turn(
            &self,
            _request: ProviderTurnRequest,
        ) -> anyhow::Result<ProviderTurnResponse> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(ProviderTurnResponse {
                blocks: vec![ModelBlock::Text {
                    text: "settled".into(),
                }],
                stop_reason: None,
                input_tokens: 0,
                output_tokens: 0,
                cache_usage: None,
                normalized_token_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            })
        }
    }

    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut fixture_cfg =
        holon_runtime::test_env::load_fixture_config(home.path()).expect("fixture config");
    fixture_cfg.user_home_dir = Some(home.path().to_path_buf());
    {
        let openai = fixture_cfg
            .providers
            .get_mut(&crate::config::ProviderId::openai())
            .expect("openai provider registered");
        openai.auth.source = crate::config::CredentialSource::None;
        openai.auth.kind = crate::config::CredentialKind::None;
    }
    assert!(fixture_cfg.default_provider_ready());
    let host = crate::host::RuntimeHost::new_with_provider(
        fixture_cfg,
        Arc::new(HoldTurnProvider {
            entered: entered.clone(),
            release: release.clone(),
        }),
    )
    .unwrap();
    host.ensure_default_agent_identity().unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let target = "reborn-active-turn";

    let entered_wait = entered.notified();
    tokio::pin!(entered_wait);
    entered_wait.as_mut().enable();

    let (create_status, _, create_body) = send_json_with_request_id(
        &app,
        "POST",
        &format!("/api/control/agents/{target}/create"),
        Some(json!({})),
    )
    .await;
    assert_eq!(create_status, StatusCode::ACCEPTED, "{create_body}");
    tokio::time::timeout(Duration::from_secs(5), &mut entered_wait)
        .await
        .expect("background bootstrap intro turn must enter provider");

    // Deleting while the background intro turn is active reproduces the exact HTTP 500
    // `runtime_db_error` signature and exposes full non-distorting attribution showing it is an
    // unsettled execution callback rollback (no SQLite numeric code, deletion not accepted, no job).
    let (status, request_id, body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(request_id.is_some());
    assert_eq!(body["code"], json!("runtime_db_error"));
    assert_eq!(body["domain"], json!("storage"));
    assert_eq!(body["retryable"], json!(false));
    assert_eq!(body["context"]["actor"], json!("control_request"));
    assert_eq!(body["context"]["deletion_stage"], json!("job_transaction"));
    assert_eq!(
        body["context"]["operation"],
        json!("agent_deletion.job_transaction")
    );
    assert_eq!(body["context"]["phase"], json!("callback"));
    assert_eq!(body["context"]["deletion_accepted"], json!("not_accepted"));
    assert_eq!(
        body["context"]["persistence_certainty"],
        json!("definitely_not_committed")
    );
    assert_eq!(body["context"]["sqlite_code_status"], json!("missing"));
    assert_eq!(
        body["context"]["error_category"],
        json!("deletion_execution_unsettled")
    );
    assert_eq!(
        body["context"]["missing_evidence"],
        json!("no_matching_terminal_evidence")
    );
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(target)
        .unwrap()
        .is_none());

    release.notify_waiters();
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn public_delete_controlled_coordinator_and_idempotent_poll_interleaving_converges_and_recreates(
) {
    use crate::host::DeletionCoordinatorPhaseHook;

    let (_home, host) = test_host();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let target = "reborn-interleaved";
    host.create_named_agent(target, None).await.unwrap();
    assert_eq!(
        host.agent_identity_record(target)
            .unwrap()
            .unwrap()
            .incarnation,
        1
    );

    let fence_gate =
        DeletionCoordinatorPhaseHook::pause_at_phase(target, AgentDeletionPhase::Fence);
    host.set_deletion_coordinator_phase_hook(Some(fence_gate.clone()));
    host.spawn_daemon_deletion_coordinator();

    // 1. Submit non-force public deletion.
    let (submit_status, _, submit_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(submit_status, StatusCode::OK, "{submit_body}");
    assert_eq!(submit_body["created"], json!(true));
    assert_eq!(submit_body["job"]["status"], json!("pending"));
    let deletion_id = submit_body["job"]["deletion_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Interleave idempotent HTTP DELETE polls at Fence, Workspace, Index, and Finalize.
    tokio::time::timeout(Duration::from_secs(5), fence_gate.wait_reached())
        .await
        .expect("reach Fence");
    let (p1_status, _, p1_body) = send_json_with_request_id(
        &app,
        "DELETE",
        &format!("/api/control/agents/{target}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(p1_status, StatusCode::OK, "{p1_body}");
    assert_eq!(p1_body["created"], json!(false));
    assert_eq!(p1_body["job"]["deletion_id"], json!(deletion_id));

    let mut active_gate = fence_gate;
    for next_phase in [
        AgentDeletionPhase::Workspace,
        AgentDeletionPhase::Index,
        AgentDeletionPhase::Finalize,
    ] {
        let next_gate = DeletionCoordinatorPhaseHook::pause_at_phase(target, next_phase);
        host.set_deletion_coordinator_phase_hook(Some(next_gate.clone()));
        active_gate.release();
        // Wait for the newly armed phase barrier and fire an idempotent poll in the same DB.
        tokio::time::timeout(Duration::from_secs(5), next_gate.wait_reached())
            .await
            .unwrap_or_else(|_| panic!("reach {next_phase:?}"));
        let (poll_status, _, poll_body) = send_json_with_request_id(
            &app,
            "DELETE",
            &format!("/api/control/agents/{target}"),
            Some(json!({})),
        )
        .await;
        assert_eq!(poll_status, StatusCode::OK, "{poll_body}");
        assert_eq!(poll_body["created"], json!(false));
        assert_eq!(poll_body["job"]["deletion_id"], json!(deletion_id));
        active_gate = next_gate;
    }
    host.set_deletion_coordinator_phase_hook(None);
    active_gate.release();

    // 3. Wait for Finalize completion via idempotent polling, then verify same-ID recreation
    //    advances incarnation from 1 to 2.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let Some(job) = host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(target)
                .unwrap()
            else {
                unreachable!("deletion job must persist");
            };
            if job.status == AgentDeletionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("coordinator must complete Finalize");

    let (identity, final_job) = host.operator_agent_deletion_status(target).unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);

    let recreated = host
        .create_public_named_agent(target, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.status, AgentRegistryStatus::Active);
    assert_eq!(recreated.identity.incarnation, 2);

    host.shutdown().await.unwrap();
}
