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
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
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
