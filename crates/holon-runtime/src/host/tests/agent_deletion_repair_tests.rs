// Focused #5712 acceptance tests for historical deletion-limbo diagnosis and
// explicit repair/reconcile.

use super::*;
use crate::deletion::DELETION_MAX_ATTEMPTS;
use crate::host::PublicAgentError;
use crate::types::{
    AgentCleanupPreflightVerdict, AgentDeletionJob, AgentDeletionRepairNextAction,
    AgentDeletionRepairRequest, AgentDeletionRepairVerdict, AgentDurability, CallbackDeliveryMode,
    ExecutionRootEntry, WorkspaceOccupancyRecord,
};

fn seed_history_limbo_identity(host: &RuntimeHost, agent_id: &str, incarnation: u64) {
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.incarnation = incarnation;
    identity.status = AgentRegistryStatus::Active;
    host.append_agent_identity(&identity).unwrap();
}

fn seed_ephemeral_limbo_child(
    host: &RuntimeHost,
    agent_id: &str,
    incarnation: u64,
) -> AgentIdentityRecord {
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent".into()),
        Some(format!("task:spawn:{agent_id}")),
    );
    identity.durability = Some(AgentDurability::Ephemeral);
    identity.incarnation = incarnation;
    identity.status = AgentRegistryStatus::Active;
    host.append_agent_identity(&identity).unwrap();
    identity
}

fn insert_deletion_job(
    host: &RuntimeHost,
    agent_id: &str,
    deletion_id: &str,
    status: AgentDeletionStatus,
    phase: AgentDeletionPhase,
    expected_identity_revision: u64,
    attempts: u32,
) -> AgentDeletionJob {
    let job = AgentDeletionJob {
        deletion_id: deletion_id.into(),
        agent_id: agent_id.into(),
        mode: AgentDeletionMode::Delete,
        status,
        phase,
        requested_by: "operator".into(),
        expected_identity_revision,
        cascade_supervised_children: false,
        archive_path: None,
        attempts,
        last_error: Some("stopped deletion".into()),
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
    let status_s = format!("{status:?}").to_lowercase();
    let phase_s = format!("{phase:?}").to_lowercase();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO agent_deletion_jobs (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    deletion_id,
                    agent_id,
                    status_s,
                    phase_s,
                    job.created_at.to_rfc3339(),
                    job.updated_at.to_rfc3339(),
                    serde_json::to_string(&job)?,
                ],
            )?;
            Ok(())
        })
        .unwrap();
    job
}

fn repair_request_from(
    response: &crate::types::AgentDeletionRepairResponse,
    apply: bool,
) -> AgentDeletionRepairRequest {
    AgentDeletionRepairRequest {
        expected_incarnation: response.diagnostic.expected_incarnation,
        deletion_id: response.diagnostic.deletion_id.clone(),
        observed_phase: response.diagnostic.observed_phase.unwrap(),
        identity_revision: response.diagnostic.identity_revision,
        job_revision: response.diagnostic.job_revision.unwrap(),
        evidence_revision: response.diagnostic.evidence_revision,
        evidence_hash: response.diagnostic.evidence_hash.clone(),
        confirmation_token: response.diagnostic.confirmation_token.clone(),
        apply,
    }
}

fn target_repair_audit_count(host: &RuntimeHost, agent_id: &str) -> i64 {
    host.runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1 AND kind = 'agent_deletion_repair'",
            [agent_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
}

fn repair_audit_count(host: &RuntimeHost, agent_id: &str) -> i64 {
    host.runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_events
             WHERE kind = 'agent_deletion_repair'
               AND (
                 agent_id = ?1
                 OR (
                   agent_id IS NULL
                   AND (
                     json_extract(data_json, '$.data.agent_id') = ?1
                     OR json_extract(data_json, '$.agent_id') = ?1
                   )
                 )
               )",
            [agent_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
}

#[tokio::test]
async fn status_reports_history_limbo_without_runtime_error() {
    let (_home, host) = test_host();
    seed_history_limbo_identity(&host, "limbo-status", 2);

    let detail = host.operator_agent_detail("limbo-status").unwrap();
    let diagnostic = detail
        .history_limbo
        .as_ref()
        .expect("active identity missing canonical relations must expose history_limbo");
    assert_eq!(
        diagnostic.canonical_relations_status, "missing",
        "limbo diagnosis should name the missing canonical relation projection"
    );
    assert!(diagnostic.verdict == AgentDeletionRepairVerdict::ManualIntervention);
    assert_eq!(
        diagnostic.next_action,
        AgentDeletionRepairNextAction::ManualIntervention
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn inspect_repair_is_zero_side_effect_and_apply_is_idempotent_audited() {
    let (_home, host) = test_host();
    let agent_id = "limbo-repair";
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent".into()),
        Some("task:spawn:limbo-repair".into()),
    );
    identity.durability = Some(AgentDurability::Ephemeral);
    identity.incarnation = 3;
    identity.status = AgentRegistryStatus::Active;
    host.append_agent_identity(&identity).unwrap();

    let mut job = AgentDeletionJob {
        deletion_id: "del-repair-1".into(),
        agent_id: agent_id.into(),
        mode: AgentDeletionMode::Delete,
        status: AgentDeletionStatus::Quarantined,
        phase: AgentDeletionPhase::Archive,
        requested_by: "operator".into(),
        expected_identity_revision: identity.revision,
        cascade_supervised_children: false,
        archive_path: None,
        attempts: 1,
        last_error: Some("archived".into()),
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
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO agent_deletion_jobs (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["del-repair-1", agent_id, "quarantined", "archive", job.created_at.to_rfc3339(), job.updated_at.to_rfc3339(), serde_json::to_string(&job)?],
        )?;
        Ok(())
    }).unwrap();

    let first = host.inspect_deletion_repair(agent_id).await.unwrap();
    assert!(first.dry_run && !first.applied);
    let second = host.inspect_deletion_repair(agent_id).await.unwrap();
    assert_eq!(
        first.diagnostic.evidence_hash,
        second.diagnostic.evidence_hash
    );
    assert_eq!(
        first.diagnostic.confirmation_token,
        second.diagnostic.confirmation_token
    );

    let request = AgentDeletionRepairRequest {
        expected_incarnation: first.diagnostic.expected_incarnation,
        deletion_id: first.diagnostic.deletion_id.clone(),
        observed_phase: first.diagnostic.observed_phase.unwrap(),
        identity_revision: first.diagnostic.identity_revision,
        job_revision: first.diagnostic.job_revision.unwrap(),
        evidence_revision: first.diagnostic.evidence_revision,
        evidence_hash: first.diagnostic.evidence_hash.clone(),
        confirmation_token: first.diagnostic.confirmation_token.clone(),
        apply: true,
    };
    let applied = host
        .apply_deletion_repair(agent_id, "operator", &request)
        .await
        .unwrap();
    assert!(applied.applied && !applied.idempotent);
    assert_eq!(applied.before.identity_status, AgentRegistryStatus::Active);
    assert_eq!(applied.after.identity_status, AgentRegistryStatus::Deleting);
    let replay = host
        .apply_deletion_repair(agent_id, "operator", &request)
        .await
        .unwrap();
    assert!(replay.applied && replay.idempotent);
    assert_eq!(replay.audit_id, applied.audit_id);
    let mut stale_request = request.clone();
    stale_request.evidence_revision = stale_request.evidence_revision.saturating_add(1);
    assert!(
        host.apply_deletion_repair(agent_id, "operator", &stale_request)
            .await
            .is_err(),
        "same evidence hash must not make a request with a different evidence revision idempotent"
    );

    // Once reconciled, the job is visible as a resumable deleting job rather
    // than an invisible Active identity. Applying again without apply=true is
    // still a read-only dry-run and does not mutate the reconciled job.
    let reconciled = host.inspect_deletion_repair(agent_id).await.unwrap();
    assert_eq!(
        reconciled.diagnostic.identity_status,
        AgentRegistryStatus::Deleting
    );
    assert_eq!(
        reconciled.diagnostic.deletion_status,
        Some(AgentDeletionStatus::Pending)
    );
    assert_eq!(
        repair_audit_count(&host, agent_id),
        1,
        "only the applied repair is audited"
    );
    assert_eq!(
        target_repair_audit_count(&host, agent_id),
        0,
        "repair audit must be host-scoped, never written into target private history"
    );

    let _ = &mut job;
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn inspect_repair_fails_closed_when_canonical_relations_are_missing() {
    let (_home, host) = test_host();
    seed_history_limbo_identity(&host, "limbo-blocked", 1);

    let response = host
        .inspect_deletion_repair("limbo-blocked")
        .await
        .expect("inspection should return a fail-closed diagnostic without mutating state");
    assert!(!response.diagnostic.safe_to_repair);
    assert!(response
        .diagnostic
        .blockers
        .iter()
        .any(|blocker| blocker == "deletion_job_missing"));
    assert_eq!(
        response.diagnostic.next_action,
        AgentDeletionRepairNextAction::ManualIntervention
    );
    let identity = host
        .agent_identity_record("limbo-blocked")
        .unwrap()
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Active);
    host.shutdown().await.unwrap();
}

fn repair_proof_generations(host: &RuntimeHost) -> (i64, i64) {
    host.runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT event_generation, verified_event_generation
             FROM observer_sync_capability_verifications
             WHERE capability = 'event_projection_effect_complete'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

#[tokio::test]
async fn repair_audit_uses_standard_append_and_replays_without_legacy_proof_maintenance() {
    let (_home, host) = test_host();
    let agent_id = "limbo-proof";
    let identity = seed_ephemeral_limbo_child(&host, agent_id, 2);
    let _job = insert_deletion_job(
        &host,
        agent_id,
        "del-proof-1",
        AgentDeletionStatus::Quarantined,
        AgentDeletionPhase::Archive,
        identity.revision,
        1,
    );

    // Scheme C (#5808): the whole-inventory proof row is no longer maintained
    // by repair or ordinary appends and no longer gates capability; it stays
    // as a legacy diagnostic row with stable generations.
    let before = repair_proof_generations(&host);

    let first = host.inspect_deletion_repair(agent_id).await.unwrap();
    let request = repair_request_from(&first, true);
    let applied = host
        .apply_deletion_repair(agent_id, "operator", &request)
        .await
        .unwrap();
    assert!(applied.applied);
    let audit_id = applied
        .audit_id
        .clone()
        .expect("applied repair returns an audit id");

    // 1. The repair audit goes through the trusted append path inside the
    //    repair transaction; the retained insert trigger still advances the
    //    inventory generation, but the legacy verified generation is not
    //    maintained and no longer gates capability.
    let after = repair_proof_generations(&host);
    assert_eq!(
        (after.0, after.1),
        (before.0 + 1, before.1),
        "repair appends one event and leaves the legacy verified generation alone"
    );

    // 2. Ordinary trusted appends after the repair do not maintain the proof
    //    either; per-event classification is guaranteed by construction.
    host.runtime_db()
        .audit_events()
        .append(
            Some(agent_id),
            &holon_domain::AuditEvent::legacy("agent_heartbeat", serde_json::json!({ "seq": 1 })),
        )
        .unwrap();
    let after_append = repair_proof_generations(&host);
    assert_eq!(
        (after_append.0, after_append.1),
        (after.0 + 1, after.1),
        "ordinary appends advance the inventory generation only"
    );

    // 3. The trusted-path audit row replays idempotently without a silent
    //    skip and keeps the original audit id.
    let replay = host
        .apply_deletion_repair(agent_id, "operator", &request)
        .await
        .unwrap();
    assert!(replay.idempotent);
    assert_eq!(replay.audit_id, Some(audit_id.clone()));

    // 4. Pre-trusted-path rows stored the audit directly in data_json under the
    //    target agent; new trusted-path rows are host-scoped (`agent_id IS NULL`),
    //    and legacy target-scoped direct rows must still replay with their original
    //    audit id.
    assert_eq!(
        target_repair_audit_count(&host, agent_id),
        0,
        "new trusted-path repair audit must be host-scoped"
    );
    let (row_id, raw_envelope): (String, String) = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT audit_event_id, data_json FROM audit_events
             WHERE agent_id IS NULL AND kind = 'agent_deletion_repair'
               AND json_extract(data_json, '$.data.agent_id') = ?1
             ORDER BY event_seq DESC LIMIT 1",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(row_id, audit_id, "the trusted append keeps the audit id");
    let envelope: serde_json::Value = serde_json::from_str(&raw_envelope).unwrap();
    let audit_payload = envelope["data"].clone();
    assert!(
        audit_payload
            .get("audit_id")
            .is_some_and(|id| id == &serde_json::json!(audit_id)),
        "trusted rows carry the audit in the event payload: {audit_payload}"
    );
    let mut legacy_payload = audit_payload.clone();
    legacy_payload["audit_id"] = json!("legacy-direct-audit-row");
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO audit_events (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
             VALUES (?1, (SELECT COALESCE(MAX(event_seq), 0) + 1 FROM audit_events WHERE agent_id = ?2),
                     ?2, 'agent_deletion_repair', ?3, ?4)",
            rusqlite::params![
                "legacy-direct-audit-row",
                agent_id,
                "2999-01-01T00:00:00.000Z",
                legacy_payload.to_string(),
            ],
        )
        .unwrap();
    let legacy_replay = host
        .apply_deletion_repair(agent_id, "operator", &request)
        .await
        .unwrap();
    assert!(legacy_replay.idempotent);
    assert_eq!(
        legacy_replay.audit_id,
        Some("legacy-direct-audit-row".to_string()),
        "old-format direct rows must replay instead of being silently skipped"
    );

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn safe_cleanup_preflight_reports_insufficient_evidence_for_active_limbo() {
    let (_home, host) = test_host();

    // AC3-preflight: Active identity missing canonical relation rows must never
    // fail with a 500/runtime error; it returns structured InsufficientEvidence.
    // Note: `safe_cleanup.rs:456-462` (`canonical_relations_missing`) is a
    // defensive-only branch unreachable for an existing Active identity because
    // `canonical_relations_from_connection` returns `Ok(Some(projection))`
    // whenever `agent_identities` exists, expressing missing relation records
    // through axis-level evidence tokens instead.
    let agent_id = "limbo-preflight";
    let identity = seed_ephemeral_limbo_child(&host, agent_id, 2);

    let preflight = host
        .preflight_control_plane_agent_cleanup(agent_id, identity.incarnation)
        .await
        .expect("safe-delete preflight must return structured insufficient evidence, not an error");
    assert_eq!(
        preflight.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(!preflight.safe_to_submit);
    assert_eq!(preflight.reason_code, "agent_cleanup_insufficient_evidence");
    assert!(
        preflight
            .missing_evidence
            .iter()
            .any(|item| item == "lifecycle_attachment_evidence_missing"),
        "expected lifecycle_attachment_evidence_missing, got {:?}",
        preflight.missing_evidence
    );
    assert!(
        preflight
            .missing_evidence
            .iter()
            .any(|item| item == "LifecycleAttachment:MissingEvidence"),
        "expected LifecycleAttachment:MissingEvidence, got {:?}",
        preflight.missing_evidence
    );

    let after = host.agent_identity_record(agent_id).unwrap().unwrap();
    assert_eq!(after.status, AgentRegistryStatus::Active);
    assert_eq!(after.revision, identity.revision);

    // Without inline durability either, both durability and lifecycle attachment
    // missing-evidence tokens are reported structurally without a runtime error.
    let no_dur_agent = "limbo-preflight-no-dur";
    let mut no_dur_id = AgentIdentityRecord::new(
        no_dur_agent,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent".into()),
        Some("task:spawn:limbo-preflight-no-dur".into()),
    );
    no_dur_id.durability = None;
    no_dur_id.incarnation = 2;
    no_dur_id.status = AgentRegistryStatus::Active;
    host.append_agent_identity(&no_dur_id).unwrap();

    let no_dur_preflight = host
        .preflight_control_plane_agent_cleanup(no_dur_agent, no_dur_id.incarnation)
        .await
        .expect("safe-delete preflight with missing durability & relations must not error");
    assert_eq!(
        no_dur_preflight.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(!no_dur_preflight.safe_to_submit);
    assert!(no_dur_preflight
        .missing_evidence
        .iter()
        .any(|item| item == "durability_evidence_missing"));
    assert!(no_dur_preflight
        .missing_evidence
        .iter()
        .any(|item| item == "lifecycle_attachment_evidence_missing"));

    // Missing identity also returns structured NotApplicable instead of 500.
    let missing_preflight = host
        .preflight_control_plane_agent_cleanup("limbo-nonexistent", 1)
        .await
        .expect("safe-delete preflight for missing identity must return structured response");
    assert_eq!(
        missing_preflight.verdict,
        AgentCleanupPreflightVerdict::NotApplicable
    );
    assert_eq!(
        missing_preflight.reason_code,
        "agent_cleanup_target_not_found"
    );

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn apply_repair_fails_closed_on_blockers_and_invalid_confirmation_token() {
    let (_home, host) = test_host();
    let db = host.runtime_db();

    // 1. Live runtime blocker (`active_runtime`).
    let live_agent = "limbo-live-runtime";
    let live_id = host.create_named_agent(live_agent, None).await.unwrap();
    let _loaded = host.get_operator_agent(live_agent).await.unwrap();
    insert_deletion_job(
        &host,
        live_agent,
        "del-live-rt",
        AgentDeletionStatus::Quarantined,
        AgentDeletionPhase::Archive,
        live_id.revision,
        1,
    );
    let live_inspect = host.inspect_deletion_repair(live_agent).await.unwrap();
    assert!(!live_inspect.diagnostic.safe_to_repair);
    assert_eq!(live_inspect.diagnostic.runtime_presence, "present");
    assert!(live_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "active_runtime"));
    assert!(live_inspect.diagnostic.confirmation_token.is_none());
    let live_req = repair_request_from(&live_inspect, true);
    let live_err = host
        .apply_deletion_repair(live_agent, "operator", &live_req)
        .await
        .expect_err("apply must fail closed when a live runtime is present");
    match live_err {
        PublicAgentError::DeletionRepairBlocked { blockers, .. } => {
            assert!(
                blockers.iter().any(|b| b == "active_runtime"),
                "expected active_runtime blocker, got {blockers:?}"
            );
        }
        other => panic!("expected DeletionRepairBlocked, got {other:?}"),
    }
    assert_eq!(
        host.agent_identity_record(live_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert_eq!(repair_audit_count(&host, live_agent), 0);

    // 2. Unsettled Workspace handoff blocker (`workspace_handoff_unsettled`):
    //    both a contradictory post-Workspace row with `handed_off_at IS NULL`
    //    and a job stopped at `Workspace` without `handed_off_at` must fail closed.
    let ws_agent = "limbo-ws-unsettled";
    let ws_id = seed_ephemeral_limbo_child(&host, ws_agent, 2);
    insert_deletion_job(
        &host,
        ws_agent,
        "del-ws-unsettled",
        AgentDeletionStatus::Quarantined,
        AgentDeletionPhase::Archive,
        ws_id.revision,
        1,
    );
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO deletion_handoffs (deletion_id, agent_id, incarnation, policy_version, handed_off_at, completed_at)
             VALUES (?1, ?2, ?3, 2, NULL, NULL)",
            rusqlite::params!["del-ws-unsettled", ws_agent, ws_id.incarnation as i64],
        )?;
        Ok(())
    })
    .unwrap();
    let ws_inspect = host.inspect_deletion_repair(ws_agent).await.unwrap();
    assert!(!ws_inspect.diagnostic.safe_to_repair);
    assert_eq!(
        ws_inspect.diagnostic.verdict,
        AgentDeletionRepairVerdict::BlockedWorkspaceHandoff
    );
    assert!(ws_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "workspace_handoff_unsettled"));
    let ws_req = repair_request_from(&ws_inspect, true);
    let ws_err = host
        .apply_deletion_repair(ws_agent, "operator", &ws_req)
        .await
        .expect_err("apply must fail closed on unsettled Workspace handoff");
    match ws_err {
        PublicAgentError::DeletionRepairBlocked { blockers, .. } => {
            assert!(
                blockers.iter().any(|b| b == "workspace_handoff_unsettled"),
                "expected workspace_handoff_unsettled blocker, got {blockers:?}"
            );
        }
        other => panic!("expected DeletionRepairBlocked, got {other:?}"),
    }
    assert_eq!(
        host.agent_identity_record(ws_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert_eq!(repair_audit_count(&host, ws_agent), 0);

    let ws_phase_agent = "limbo-ws-phase-unsettled";
    let ws_phase_id = seed_ephemeral_limbo_child(&host, ws_phase_agent, 2);
    insert_deletion_job(
        &host,
        ws_phase_agent,
        "del-ws-phase-unsettled",
        AgentDeletionStatus::Quarantined,
        AgentDeletionPhase::Workspace,
        ws_phase_id.revision,
        1,
    );
    let ws_phase_inspect = host.inspect_deletion_repair(ws_phase_agent).await.unwrap();
    assert!(!ws_phase_inspect.diagnostic.safe_to_repair);
    assert_eq!(
        ws_phase_inspect.diagnostic.verdict,
        AgentDeletionRepairVerdict::BlockedWorkspaceHandoff
    );
    assert!(ws_phase_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "workspace_handoff_unsettled"));
    let ws_phase_req = repair_request_from(&ws_phase_inspect, true);
    assert!(matches!(
        host.apply_deletion_repair(ws_phase_agent, "operator", &ws_phase_req)
            .await,
        Err(PublicAgentError::DeletionRepairBlocked { .. })
    ));
    assert_eq!(repair_audit_count(&host, ws_phase_agent), 0);

    // 3. Active task & residual queue blockers (`residual_tasks:1`, `residual_queue_entries:1`).
    let res_agent = "limbo-residual-work";
    let res_id = seed_ephemeral_limbo_child(&host, res_agent, 2);
    insert_deletion_job(
        &host,
        res_agent,
        "del-residual-work",
        AgentDeletionStatus::Quarantined,
        AgentDeletionPhase::Archive,
        res_id.revision,
        1,
    );
    let now = Utc::now();
    let task = TaskRecord {
        id: "task-limbo-active".into(),
        agent_id: res_agent.into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("still running".into()),
        detail: None,
        recovery: None,
    };
    db.tasks().upsert(&task).unwrap();
    let queue_entry = QueueEntryRecord {
        message_id: "msg-limbo-queued".into(),
        agent_id: res_agent.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO queue_entries (message_id, agent_id, priority, status, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'normal', 'queued', ?3, ?3, ?4)",
            rusqlite::params![
                &queue_entry.message_id,
                res_agent,
                now.to_rfc3339(),
                serde_json::to_string(&queue_entry)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();
    let res_inspect = host.inspect_deletion_repair(res_agent).await.unwrap();
    assert!(!res_inspect.diagnostic.safe_to_repair);
    assert!(res_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "residual_tasks:1"));
    assert!(res_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "residual_queue_entries:1"));
    let res_req = repair_request_from(&res_inspect, true);
    let res_err = host
        .apply_deletion_repair(res_agent, "operator", &res_req)
        .await
        .expect_err("apply must fail closed on active tasks and queued entries");
    match res_err {
        PublicAgentError::DeletionRepairBlocked { blockers, .. } => {
            assert!(
                blockers.iter().any(|b| b == "residual_tasks:1"),
                "expected residual_tasks:1 blocker, got {blockers:?}"
            );
            assert!(
                blockers.iter().any(|b| b == "residual_queue_entries:1"),
                "expected residual_queue_entries:1 blocker, got {blockers:?}"
            );
        }
        other => panic!("expected DeletionRepairBlocked, got {other:?}"),
    }
    assert_eq!(
        host.agent_identity_record(res_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert_eq!(repair_audit_count(&host, res_agent), 0);

    // 4. Missing or mismatched confirmation token is rejected without side effects.
    let tok_agent = "limbo-bad-token";
    let tok_id = seed_ephemeral_limbo_child(&host, tok_agent, 2);
    insert_deletion_job(
        &host,
        tok_agent,
        "del-bad-token",
        AgentDeletionStatus::Quarantined,
        AgentDeletionPhase::Archive,
        tok_id.revision,
        1,
    );
    let tok_inspect = host.inspect_deletion_repair(tok_agent).await.unwrap();
    assert!(tok_inspect.diagnostic.safe_to_repair);
    assert!(tok_inspect.diagnostic.confirmation_token.is_some());

    let mut missing_token_req = repair_request_from(&tok_inspect, true);
    missing_token_req.confirmation_token = None;
    assert!(
        matches!(
            host.apply_deletion_repair(tok_agent, "operator", &missing_token_req)
                .await,
            Err(PublicAgentError::StaleRepairEvidence { .. })
        ),
        "missing confirmation token must be rejected"
    );

    let mut wrong_token_req = repair_request_from(&tok_inspect, true);
    wrong_token_req.confirmation_token = Some("repair:wrong-token".into());
    assert!(
        matches!(
            host.apply_deletion_repair(tok_agent, "operator", &wrong_token_req)
                .await,
            Err(PublicAgentError::StaleRepairEvidence { .. })
        ),
        "wrong confirmation token must be rejected"
    );

    assert_eq!(
        host.agent_identity_record(tok_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent(tok_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::Quarantined
    );
    assert_eq!(repair_audit_count(&host, tok_agent), 0);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn post_repair_deletion_progresses_to_deleted_and_to_needs_attention() {
    let (_home, host) = test_host();
    let db = host.runtime_db();

    // 1. Repair reattaches a limbo deletion and drives it to Deleted / Completed.
    let del_agent = "repair-to-deleted";
    let del_id = seed_ephemeral_limbo_child(&host, del_agent, 2);
    insert_deletion_job(
        &host,
        del_agent,
        "del-repair-complete",
        AgentDeletionStatus::Abandoned,
        AgentDeletionPhase::Home,
        del_id.revision,
        1,
    );
    let inspect_ok = host.inspect_deletion_repair(del_agent).await.unwrap();
    assert!(inspect_ok.diagnostic.safe_to_repair);
    assert!(inspect_ok.diagnostic.irreversible_cleanup_started);
    let req_ok = repair_request_from(&inspect_ok, true);
    let applied_ok = host
        .apply_deletion_repair(del_agent, "operator", &req_ok)
        .await
        .unwrap();
    assert!(applied_ok.applied);
    assert_eq!(
        applied_ok.after.identity_status,
        AgentRegistryStatus::Deleting
    );
    assert_eq!(
        applied_ok.after.deletion_status,
        Some(AgentDeletionStatus::Pending)
    );
    // In-process identity cache must reflect Deleting immediately after repair
    // so subsequent deletion execution never reads stale Active.
    assert_eq!(
        host.agent_identity_record(del_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleting
    );

    let repaired_job = db
        .agent_deletions()
        .latest_for_agent(del_agent)
        .unwrap()
        .unwrap();
    host.execute_deletion_job(repaired_job).await.unwrap();

    let (final_id, final_job) = host.operator_agent_deletion_status(del_agent).unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);

    // 2. Repair followed by an unrecoverable Home failure parks explicitly in
    //    NeedsAttention while keeping identity in Deleting (never Active).
    let attn_agent = "repair-to-needs-attention";
    let attn_id = seed_ephemeral_limbo_child(&host, attn_agent, 2);
    let home_dir = host.agent_data_dir(attn_agent);
    if home_dir.exists() {
        fs::remove_dir_all(&home_dir).unwrap();
    }
    fs::create_dir_all(home_dir.parent().unwrap()).unwrap();
    fs::write(&home_dir, b"blocking-non-directory-home").unwrap();

    // Set attempts to the final retry budget slot so the unrecoverable Home
    // failure after repair transitions cleanly into NeedsAttention.
    insert_deletion_job(
        &host,
        attn_agent,
        "del-repair-attn",
        AgentDeletionStatus::Abandoned,
        AgentDeletionPhase::Home,
        attn_id.revision,
        DELETION_MAX_ATTEMPTS - 1,
    );

    let inspect_attn = host.inspect_deletion_repair(attn_agent).await.unwrap();
    assert!(inspect_attn.diagnostic.safe_to_repair);
    let req_attn = repair_request_from(&inspect_attn, true);
    let applied_attn = host
        .apply_deletion_repair(attn_agent, "operator", &req_attn)
        .await
        .unwrap();
    assert!(applied_attn.applied);

    let repaired_attn_job = db
        .agent_deletions()
        .latest_for_agent(attn_agent)
        .unwrap()
        .unwrap();
    assert!(host.execute_deletion_job(repaired_attn_job).await.is_err());

    let (after_attn_id, after_attn_job) = host.operator_agent_deletion_status(attn_agent).unwrap();
    assert_eq!(
        after_attn_id.status,
        AgentRegistryStatus::Deleting,
        "post-repair failure must keep identity Deleting, never restoring Active"
    );
    let after_attn_job = after_attn_job.expect("post-repair failed job remains persisted");
    assert_eq!(after_attn_job.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(after_attn_job.phase, AgentDeletionPhase::Home);
    assert!(after_attn_job.last_error.is_some());
    assert!(after_attn_job.required_input.is_some());

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn tombstone_blocks_same_name_creation_and_post_repair_reincarnation_does_not_inherit_residue(
) {
    let (_home, host) = test_host();
    let db = host.runtime_db();

    // Part A: Deleted tombstone with an incomplete (non-Completed) deletion job
    // deterministically blocks same-name creation with `deletion_incomplete`.
    let tombstone_agent = "tombstone-incomplete-create";
    let created_tomb = host
        .create_public_named_agent(tombstone_agent, None, None, None)
        .await
        .unwrap();
    assert_eq!(created_tomb.identity.incarnation, 1);
    let (_, mut tomb_job, _) = host
        .begin_public_agent_deletion(tombstone_agent, false, "operator")
        .await
        .unwrap();
    tomb_job.status = AgentDeletionStatus::NeedsAttention;
    tomb_job.phase = AgentDeletionPhase::Home;
    db.agent_deletions().update(&tomb_job).unwrap();
    let mut tomb_identity = host
        .agent_identity_record(tombstone_agent)
        .unwrap()
        .unwrap();
    tomb_identity.status = AgentRegistryStatus::Deleted;
    tomb_identity.revision = tomb_identity.revision.saturating_add(1);
    tomb_identity.updated_at = Utc::now();
    tomb_identity.deleted_at = Some(tomb_identity.updated_at);
    host.append_agent_identity(&tomb_identity).unwrap();

    let tomb_err = host
        .create_public_named_agent(tombstone_agent, None, None, None)
        .await
        .expect_err("Deleted tombstone with incomplete deletion job must block same-name creation");
    assert!(
        tomb_err.to_string().contains("deletion_incomplete"),
        "expected deterministic deletion_incomplete error, got: {tomb_err:#}"
    );
    assert_eq!(
        host.agent_identity_record(tombstone_agent)
            .unwrap()
            .unwrap()
            .incarnation,
        1
    );

    // Part B: Full incarnation-1 agent with queue, task, workspace, credential
    // (external trigger), and home artifact -> parked deletion -> blocked
    // recreation -> explicit repair -> Completed deletion -> same-name
    // reincarnation inherits none of incarnation 1's residue.
    let agent_id = "reincarnate-post-repair";
    let inc1 = host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(inc1.identity.incarnation, 1);

    // 1. Seed incarnation-1 home artifact.
    let old_home_file = host.agent_data_dir(agent_id).join("work/inc1-secret.txt");
    fs::create_dir_all(old_home_file.parent().unwrap()).unwrap();
    fs::write(&old_home_file, "incarnation-1 private artifact\n").unwrap();

    // 2. Seed incarnation-1 callback credential (external trigger).
    let inc1_runtime = host.get_public_agent(agent_id).await.unwrap();
    let old_trigger = inc1_runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();

    // 3. Seed incarnation-1 workspace registration, occupancy, and attached workspace.
    let now = Utc::now();
    db.execution_root_entries()
        .upsert(&ExecutionRootEntry {
            execution_root_id: "er-inc1-repair".into(),
            workspace_id: "ws-inc1-repair".into(),
            filesystem_path: PathBuf::from("/tmp/er-inc1-repair"),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            created_at: now - chrono::Duration::seconds(5),
            removed_at: None,
            worktree: None,
        })
        .unwrap();
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-inc1-repair".into(),
            execution_root_id: "er-inc1-repair".into(),
            workspace_id: "ws-inc1-repair".into(),
            holder_agent_id: agent_id.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: now,
            released_at: None,
        })
        .unwrap();
    let mut state = db.agent_states().latest(agent_id).unwrap().unwrap();
    state.attached_workspaces.push("ws-inc1-repair".into());
    db.agent_states().upsert_for_fixture(&state).unwrap();

    // 4. Seed incarnation-1 task and queue entry.
    let old_task = TaskRecord {
        id: "task-inc1-old".into(),
        agent_id: agent_id.into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("incarnation 1 task".into()),
        detail: None,
        recovery: None,
    };
    db.tasks().upsert(&old_task).unwrap();
    let old_queue = QueueEntryRecord {
        message_id: "msg-inc1-old".into(),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Processed,
        created_at: now,
        updated_at: now,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO queue_entries (message_id, agent_id, priority, status, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'normal', 'processed', ?3, ?3, ?4)",
            rusqlite::params![
                &old_queue.message_id,
                agent_id,
                now.to_rfc3339(),
                serde_json::to_string(&old_queue)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();

    // Start deletion with archival enabled and park at Archive (after Workspace
    // handoff) by planting a corrupt archive file on the final attempt.
    let (_, mut job1, _) = host
        .begin_public_agent_deletion_with_archive(agent_id, false, "operator", true)
        .await
        .unwrap();
    let archive_path = job1.archive_path.clone().expect("archive enabled");
    fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
    fs::write(&archive_path, b"corrupt-partial-archive").unwrap();
    job1.attempts = DELETION_MAX_ATTEMPTS - 1;
    db.agent_deletions().update(&job1).unwrap();
    assert!(host.execute_deletion_job(job1).await.is_err());

    let (parked_id, parked_job) = host.operator_agent_deletion_status(agent_id).unwrap();
    assert_eq!(parked_id.status, AgentRegistryStatus::Deleting);
    let parked_job = parked_job.unwrap();
    assert_eq!(parked_job.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked_job.phase, AgentDeletionPhase::Archive);

    // Unfinished deletion deterministically blocks same-name creation.
    let deleting_err = host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .expect_err("Deleting agent with parked job must block same-name creation");
    assert!(
        deleting_err.to_string().contains("deletion_incomplete"),
        "expected deterministic deletion_incomplete error, got: {deleting_err:#}"
    );

    // Fix the corrupt archive target, unlock via explicit deletion repair, verify
    // creation stays blocked while Pending, and drive deletion to Completed.
    fs::remove_file(&archive_path).unwrap();
    let inspect = host.inspect_deletion_repair(agent_id).await.unwrap();
    assert!(
        inspect.diagnostic.safe_to_repair,
        "{:?}",
        inspect.diagnostic
    );
    let repair_req = repair_request_from(&inspect, true);
    let repaired = host
        .apply_deletion_repair(agent_id, "operator", &repair_req)
        .await
        .unwrap();
    assert!(repaired.applied);
    assert_eq!(
        repaired.after.identity_status,
        AgentRegistryStatus::Deleting
    );
    assert_eq!(
        repaired.after.deletion_status,
        Some(AgentDeletionStatus::Pending)
    );

    let pending_err = host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .expect_err("repaired Pending deletion must still block creation until Completed");
    assert!(
        pending_err.to_string().contains("deletion_incomplete"),
        "expected deterministic deletion_incomplete error, got: {pending_err:#}"
    );

    let repaired_job = db
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    host.execute_deletion_job(repaired_job).await.unwrap();
    let (done_id, done_job) = host.operator_agent_deletion_status(agent_id).unwrap();
    assert_eq!(done_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job.unwrap().status, AgentDeletionStatus::Completed);

    // Now recreate the same agent ID: incarnation advances deterministically to 2
    // and inherits zero old queue, task, workspace, credential, or home state.
    let inc2 = host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(inc2.identity.incarnation, 2);
    assert_eq!(inc2.identity.status, AgentRegistryStatus::Active);

    // Old queue entry is not inherited.
    let old_queue_count: i64 = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM queue_entries WHERE agent_id = ?1 AND message_id = 'msg-inc1-old'",
            [agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        old_queue_count, 0,
        "reincarnated agent must not inherit incarnation 1 queue entries"
    );

    // Old task is not inherited.
    let old_task_count: i64 = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE owner_agent_id = ?1 AND task_id = 'task-inc1-old'",
            [agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        old_task_count, 0,
        "reincarnated agent must not inherit incarnation 1 tasks"
    );

    // Old workspace and occupancy are not inherited.
    let inc2_state = db.agent_states().latest(agent_id).unwrap().unwrap();
    assert!(
        !inc2_state
            .attached_workspaces
            .iter()
            .any(|ws| ws == "ws-inc1-repair"),
        "reincarnated agent must not inherit incarnation 1 attached workspaces"
    );
    assert!(
        inc2_state
            .active_workspace_entry
            .as_ref()
            .is_none_or(|e| e.workspace_id != "ws-inc1-repair"),
        "reincarnated agent must not inherit incarnation 1's active workspace projection"
    );
    assert!(inc2_state.worktree_session.is_none());
    assert!(
        db.workspace_occupancies()
            .latest_all()
            .unwrap()
            .iter()
            .all(|occ| occ.holder_agent_id != agent_id || occ.released_at.is_some()),
        "reincarnated agent must not inherit incarnation 1 workspace occupancies"
    );

    // Old credentials (external triggers) are not inherited; a new trigger is fresh.
    let existing_triggers = db.external_triggers().latest_all().unwrap();
    assert!(
        !existing_triggers
            .iter()
            .any(|t| t.external_trigger_id == old_trigger.external_trigger_id),
        "reincarnated agent must not retain incarnation 1 external trigger credential"
    );
    let inc2_runtime = host.get_public_agent(agent_id).await.unwrap();
    let new_trigger = inc2_runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();
    assert_ne!(
        new_trigger.external_trigger_id,
        old_trigger.external_trigger_id
    );
    assert_ne!(new_trigger.trigger_url, old_trigger.trigger_url);

    // Old AgentHome artifact is not inherited.
    assert!(
        !old_home_file.exists(),
        "reincarnated agent must not inherit incarnation 1 home files"
    );

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn detail_limbo_and_repair_inspection_bypass_blocked_writer_and_preserve_canonical_predicates(
) {
    let (_home, host) = test_host();
    let db = host.runtime_db().clone();

    // 1. Derived-only relation sources (zero `Canonical` rows in `agent_relation_records`):
    //    `canonical_relations_from_connection` returns `Some(projection)` with inferred/defaulted
    //    sources, which must NOT falsely short-circuit `history_limbo_diagnostic`.
    let derived_only = "limbo-derived-only";
    seed_ephemeral_limbo_child(&host, derived_only, 1);
    let projection = db.agent_canonical_relations().latest(derived_only).unwrap();
    assert!(
        projection.is_some(),
        "legacy child identity yields a derived projection even without canonical relation rows"
    );
    assert!(
        db.agent_deletions()
            .history_limbo_diagnostic(derived_only, false)
            .unwrap()
            .is_some_and(|diag| diag.canonical_relations_status == "missing"),
        "derived-only relation sources must still report canonical_relations_status=missing limbo"
    );

    // 2. Healthy Active agent WITH Canonical relation rows + Abandoned job before vs across
    //    the irreversible cleanup boundary, plus Deleting / stopped dry-run distinction.
    let canonical_agent = "limbo-canonical-boundary";
    host.create_public_named_agent(canonical_agent, None, None, None)
        .await
        .unwrap();
    host.unload_runtime(canonical_agent).await;
    let identity = host
        .agent_identity_record(canonical_agent)
        .unwrap()
        .unwrap();
    assert!(
        db.agent_deletions()
            .history_limbo_diagnostic(canonical_agent, false)
            .unwrap()
            .is_none(),
        "healthy Active agent with Canonical relations must short-circuit to None"
    );

    // Abandoned job BEFORE irreversible boundary (Quiesce): history_limbo is None,
    // while dry-run inspect_deletion_repair still surfaces the stopped job.
    insert_deletion_job(
        &host,
        canonical_agent,
        "del-before-boundary",
        AgentDeletionStatus::Abandoned,
        AgentDeletionPhase::Quiesce,
        identity.revision,
        1,
    );
    assert!(
        db.agent_deletions()
            .history_limbo_diagnostic(canonical_agent, false)
            .unwrap()
            .is_none(),
        "Active + Canonical + Abandoned before irreversible cleanup must not be history_limbo"
    );
    let stopped_before = host
        .inspect_deletion_repair(canonical_agent)
        .await
        .expect("dry-run inspect must still show stopped Abandoned job before boundary");
    assert!(!stopped_before.diagnostic.irreversible_cleanup_started);

    // Advance phase across irreversible boundary (Home) while identity remains Active:
    // both history_limbo_diagnostic and inspect_deletion_repair now return Some/Ok.
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_deletion_jobs WHERE agent_id = ?1",
            [canonical_agent],
        )?;
        Ok(())
    })
    .unwrap();
    insert_deletion_job(
        &host,
        canonical_agent,
        "del-across-boundary",
        AgentDeletionStatus::Abandoned,
        AgentDeletionPhase::Home,
        identity.revision,
        1,
    );
    assert!(
        db.agent_deletions()
            .history_limbo_diagnostic(canonical_agent, false)
            .unwrap()
            .is_some_and(|diag| diag.irreversible_cleanup_started),
        "Active + Canonical + Abandoned across irreversible boundary must report history_limbo"
    );

    // Deleting identity: history_limbo_diagnostic is None (not Active),
    // while dry-run inspect_deletion_repair still returns Ok.
    let deleting_agent = "limbo-deleting-status";
    host.create_public_named_agent(deleting_agent, None, None, None)
        .await
        .unwrap();
    host.unload_runtime(deleting_agent).await;
    host.begin_public_agent_deletion(deleting_agent, false, "operator")
        .await
        .unwrap();
    assert!(db
        .agent_deletions()
        .history_limbo_diagnostic(deleting_agent, false)
        .unwrap()
        .is_none());
    assert_eq!(
        host.inspect_deletion_repair(deleting_agent)
            .await
            .unwrap()
            .diagnostic
            .identity_status,
        AgentRegistryStatus::Deleting
    );

    // 3. Writer queue occupied: hold an uncommitted writer transaction on a separate thread
    //    and verify GET /detail (`operator_agent_detail`), `history_limbo_diagnostic`, and
    //    `inspect_deletion_repair` all complete on the reader pool without blocking on writer.
    let (writer_ready_tx, writer_ready_rx) = std::sync::mpsc::channel();
    let (writer_release_tx, writer_release_rx) = std::sync::mpsc::channel();
    let writer_db = db.clone();
    let held_writer = std::thread::spawn(move || {
        writer_db
            .transaction(|tx| {
                tx.execute_batch("SELECT 1")?;
                writer_ready_tx.send(()).unwrap();
                writer_release_rx.recv().unwrap();
                Ok(())
            })
            .unwrap();
    });
    writer_ready_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("writer transaction did not acquire write lock");

    let detail_host = host.clone();
    let detail = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || {
            (
                detail_host.operator_agent_detail(derived_only).unwrap(),
                detail_host.operator_agent_detail(canonical_agent).unwrap(),
                detail_host
                    .runtime_db()
                    .agent_deletions()
                    .history_limbo_diagnostic(canonical_agent, false)
                    .unwrap(),
            )
        }),
    )
    .await
    .expect("operator_agent_detail and history_limbo_diagnostic must not wait for writer queue")
    .unwrap();
    assert!(detail.0.history_limbo.is_some());
    assert!(detail.1.history_limbo.is_some());
    assert!(detail.2.is_some());

    let inspected = tokio::time::timeout(
        Duration::from_secs(2),
        host.inspect_deletion_repair(deleting_agent),
    )
    .await
    .expect("inspect_deletion_repair dry-run must not wait for writer queue")
    .unwrap();
    assert!(inspected.dry_run);

    writer_release_tx.send(()).unwrap();
    held_writer.join().unwrap();
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn parent_cleanup_post_index_home_checkout_repair_completes_across_restart_without_quiesce_reentry(
) {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let agent_id = "safe-cleanup-home-checkout-5850";
    let child = retained_cleanup_fixture(&host, agent_id);
    let home_dir = host.agent_data_dir(agent_id);
    let tmp_checkout = home_dir.join("tmp/linked");
    fs::create_dir_all(&tmp_checkout).unwrap();
    fs::write(tmp_checkout.join(".git"), "gitdir: /tmp/external-gitdir\n").unwrap();

    let job = host
        .begin_parent_agent_deletion(&parent, agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(job.mode, AgentDeletionMode::ParentCleanup);

    // 1. First pass runs through Index (retiring agent_states and target private
    //    history) and parks at Home on the simulated linked checkout.
    let err = host.execute_deletion_job(job.clone()).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("possible linked checkout"),
        "expected linked-checkout stop at Home, got: {err:#}"
    );
    let parked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(parked.deletion_id, job.deletion_id);
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked.phase, AgentDeletionPhase::Home);
    assert_eq!(parked.attempts, 1);
    assert!(
        host.runtime_db()
            .agent_states()
            .latest(agent_id)
            .unwrap()
            .is_none(),
        "Index purge must have retired agent_states before Home"
    );
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        agent_id,
    )
    .unwrap();

    // Irreversible abandon must remain rejected after Index.
    let abandon_err = host
        .resolve_agent_deletion(
            agent_id,
            crate::types::AgentDeletionResolution::Abandon,
            "operator",
        )
        .await
        .unwrap_err();
    assert!(
        format!("{abandon_err:#}").contains("irreversible_cleanup_started")
            || format!("{abandon_err:#}").contains("irreversible"),
        "expected post-Index abandon rejection, got: {abandon_err:#}"
    );

    // 2. While the checkout blocker is still present, dry-run and apply repair
    //    must keep Home protection intact and must not write target-scoped
    //    private audit residue or regress back to Fence/Quiesce.
    let inspect_blocked = host.inspect_deletion_repair(agent_id).await.unwrap();
    assert!(inspect_blocked.diagnostic.safe_to_repair);
    assert_eq!(
        inspect_blocked.diagnostic.observed_phase,
        Some(AgentDeletionPhase::Home)
    );
    assert_eq!(
        inspect_blocked.after.observed_phase,
        Some(AgentDeletionPhase::Home)
    );
    let dry_run_req = repair_request_from(&inspect_blocked, false);
    let dry_run = host
        .apply_deletion_repair(agent_id, "operator", &dry_run_req)
        .await
        .unwrap();
    assert!(dry_run.dry_run && !dry_run.applied);
    assert!(dry_run.audit_id.is_some());
    assert_eq!(
        target_repair_audit_count(&host, agent_id),
        0,
        "dry-run repair audit must not write into target private audit_events"
    );

    let first_apply_req = repair_request_from(&inspect_blocked, true);
    let first_apply = host
        .apply_deletion_repair(agent_id, "operator", &first_apply_req)
        .await
        .unwrap();
    assert!(first_apply.applied && !first_apply.idempotent);
    assert_eq!(
        first_apply.after.observed_phase,
        Some(AgentDeletionPhase::Home)
    );
    assert_eq!(
        target_repair_audit_count(&host, agent_id),
        0,
        "applied repair audit must not write into target private audit_events"
    );
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        agent_id,
    )
    .unwrap();

    let pending_blocked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(pending_blocked.phase, AgentDeletionPhase::Home);
    let still_blocked_err = host
        .execute_deletion_job(pending_blocked)
        .await
        .unwrap_err();
    assert!(
        format!("{still_blocked_err:#}").contains("possible linked checkout"),
        "expected Home checkout protection to hold without regressing to Quiesce, got: {still_blocked_err:#}"
    );
    let reparked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(reparked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(reparked.phase, AgentDeletionPhase::Home);
    assert_eq!(reparked.attempts, 2);

    // 3. Remove the checkout blocker. The expired repair request from attempt 1
    //    must be rejected; fresh evidence reattaches at Home idempotently, and
    //    restarting the host completes the exact same job to Deleted.
    fs::remove_dir_all(&tmp_checkout).unwrap();
    assert!(
        matches!(
            host.apply_deletion_repair(agent_id, "operator", &first_apply_req)
                .await,
            Err(PublicAgentError::StaleRepairEvidence { .. })
        ),
        "expired repair request from prior parked attempt must be rejected"
    );

    let inspect_clear = host.inspect_deletion_repair(agent_id).await.unwrap();
    assert!(inspect_clear.diagnostic.safe_to_repair);
    assert_eq!(
        inspect_clear.diagnostic.observed_phase,
        Some(AgentDeletionPhase::Home)
    );
    let second_apply_req = repair_request_from(&inspect_clear, true);
    let second_apply = host
        .apply_deletion_repair(agent_id, "operator", &second_apply_req)
        .await
        .unwrap();
    assert!(second_apply.applied && !second_apply.idempotent);
    let replay = host
        .apply_deletion_repair(agent_id, "operator", &second_apply_req)
        .await
        .unwrap();
    assert!(replay.applied && replay.idempotent);
    assert_eq!(replay.audit_id, second_apply.audit_id);

    let host_audit_count: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_events
             WHERE agent_id IS NULL AND kind = 'agent_deletion_repair'
               AND json_extract(data_json, '$.data.agent_id') = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        host_audit_count, 3,
        "expected exactly dry_run + first apply + second apply (no duplicate on replay)"
    );
    assert_eq!(target_repair_audit_count(&host, agent_id), 0);

    let config = (*host.config()).clone();
    host.shutdown().await.unwrap();
    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    restarted.spawn_daemon_deletion_coordinator();
    for _ in 0..100 {
        if restarted
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .is_some_and(|j| j.status == AgentDeletionStatus::Completed)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let (final_id, final_job) = restarted.operator_agent_deletion_status(agent_id).unwrap();
    let final_job = final_job.expect("completed deletion job");
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.deletion_id, job.deletion_id);
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    assert_eq!(final_job.attempts, 3);
    assert!(!home_dir.exists(), "AgentHome must be removed");
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        restarted.runtime_db(),
        agent_id,
    )
    .unwrap();

    // 4. Recreating the same agent_id advances incarnation; replaying incarnation
    //    1's applied repair request against incarnation 2 must be rejected.
    let recreated = restarted
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.incarnation, child.incarnation + 1);
    assert!(
        matches!(
            restarted
                .apply_deletion_repair(agent_id, "operator", &second_apply_req)
                .await,
            Err(PublicAgentError::StaleRepairEvidence { .. })
        ),
        "cross-incarnation replay of incarnation 1 repair request must be rejected"
    );

    restarted.shutdown().await.unwrap();
}

fn insert_legacy_target_repair_audit(
    host: &RuntimeHost,
    agent_id: &str,
    audit: &crate::types::AgentDeletionRepairAudit,
    wrapped_envelope: bool,
) {
    let db = host.runtime_db();
    db.transaction(|tx| {
        if wrapped_envelope {
            let mut event = holon_domain::AuditEvent::legacy(
                "agent_deletion_repair",
                serde_json::to_value(audit)?,
            );
            event.id = audit.audit_id.clone();
            event.created_at = audit.created_at;
            crate::runtime_db::evidence::append_audit_event_tx(tx, Some(agent_id), &event)?;
        } else {
            tx.execute(
                "INSERT INTO audit_events (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
                 VALUES (?1, (SELECT COALESCE(MAX(event_seq), 0) + 1 FROM audit_events WHERE agent_id = ?2),
                         ?2, 'agent_deletion_repair', ?3, ?4)",
                rusqlite::params![
                    audit.audit_id,
                    agent_id,
                    audit.created_at.to_rfc3339(),
                    serde_json::to_string(audit)?,
                ],
            )?;
        }
        Ok(())
    })
    .unwrap();
}

fn build_legacy_repair_audit(
    audit_id: &str,
    agent_id: &str,
    deletion_id: &str,
    incarnation: u64,
    phase: AgentDeletionPhase,
    result: &str,
    created_at: chrono::DateTime<Utc>,
) -> crate::types::AgentDeletionRepairAudit {
    let before = crate::types::AgentDeletionRepairBeforeAfter {
        identity_status: AgentRegistryStatus::Deleting,
        projection_status: "missing".into(),
        deletion_status: Some(AgentDeletionStatus::NeedsAttention),
        deletion_id: Some(deletion_id.to_owned()),
        observed_phase: Some(phase),
    };
    let after = crate::types::AgentDeletionRepairBeforeAfter {
        identity_status: AgentRegistryStatus::Deleting,
        projection_status: "missing".into(),
        deletion_status: Some(AgentDeletionStatus::Pending),
        deletion_id: Some(deletion_id.to_owned()),
        observed_phase: Some(phase),
    };
    let evidence_hash =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned();
    let repair_response = (result == "applied").then(|| {
        Box::new(crate::types::AgentDeletionRepairResponse {
            applied: true,
            dry_run: false,
            idempotent: false,
            agent_id: agent_id.to_owned(),
            diagnostic: crate::types::AgentHistoryLimboDiagnostic {
                sealed_id_cleanup: None,
                legacy_job_metadata: Vec::new(),
                state: crate::types::AgentHistoryLimboState::HistoryLimbo,
                agent_id: agent_id.to_owned(),
                identity_status: AgentRegistryStatus::Deleting,
                expected_incarnation: incarnation,
                deletion_id: Some(deletion_id.to_owned()),
                deletion_status: Some(AgentDeletionStatus::Pending),
                observed_phase: Some(phase),
                identity_revision: 1,
                job_revision: Some(1),
                evidence_revision: 1,
                projection_status: "missing".into(),
                canonical_relations_status: "present".into(),
                runtime_presence: "absent".into(),
                deletion_job: "needsattention".into(),
                safe_to_delete: true,
                safe_to_repair: false,
                irreversible_cleanup_started: true,
                verdict: AgentDeletionRepairVerdict::RepairRequired,
                next_action: AgentDeletionRepairNextAction::RepairReconcile,
                blockers: Vec::new(),
                missing_evidence: Vec::new(),
                invariants: crate::types::AgentHistoryLimboInvariants {
                    never_restore_active: true,
                    workspace_handoff_guarded: true,
                },
                before: before.clone(),
                after: after.clone(),
                evidence_hash: evidence_hash.clone(),
                confirmation_token: Some(format!(
                    "repair:{agent_id}:{deletion_id}:0123456789abcdef"
                )),
            },
            before: before.clone(),
            after: after.clone(),
            audit_id: Some(audit_id.to_owned()),
        })
    });
    crate::types::AgentDeletionRepairAudit {
        audit_id: audit_id.to_owned(),
        agent_id: agent_id.to_owned(),
        operator: "trusted_local_operator".to_owned(),
        scope: format!(
            "deletion_repair:{deletion_id}:{}",
            format!("{phase:?}").to_lowercase()
        ),
        evidence_hash,
        verdict: AgentDeletionRepairVerdict::RepairRequired,
        before,
        after,
        blockers: Vec::new(),
        result: result.to_owned(),
        created_at,
        repair_response,
    }
}

#[tokio::test]
async fn repair_replay_ignores_clock_skew_on_an_earlier_applied_audit() {
    let (_home, host) = test_host();
    let agent_id = "limbo-skew";
    let identity = seed_ephemeral_limbo_child(&host, agent_id, 2);
    let job = insert_deletion_job(
        &host,
        agent_id,
        "del-skew",
        AgentDeletionStatus::Quarantined,
        AgentDeletionPhase::Archive,
        identity.revision,
        1,
    );

    // A previous apply for this same job came from a clock running ahead.
    let prior = build_legacy_repair_audit(
        "prior-skew",
        agent_id,
        &job.deletion_id,
        identity.incarnation,
        job.phase,
        "applied",
        Utc::now() + chrono::Duration::days(1),
    );
    host.runtime_db()
        .transaction(|tx| {
            let mut event = holon_domain::AuditEvent::legacy(
                "agent_deletion_repair",
                serde_json::to_value(&prior)?,
            );
            event.id = prior.audit_id.clone();
            event.created_at = prior.created_at;
            crate::runtime_db::evidence::append_audit_event_tx(tx, None, &event)?;
            Ok(())
        })
        .unwrap();

    let inspect = host.inspect_deletion_repair(agent_id).await.unwrap();
    let request = repair_request_from(&inspect, true);
    let applied = host
        .apply_deletion_repair(agent_id, "operator", &request)
        .await
        .unwrap();
    assert!(applied.applied && !applied.idempotent);
    let replay = host
        .apply_deletion_repair(agent_id, "operator", &request)
        .await
        .unwrap();
    assert!(replay.applied && replay.idempotent);
    assert_eq!(replay.audit_id, applied.audit_id);
    assert_eq!(repair_audit_count(&host, agent_id), 2);
}

#[tokio::test]
async fn legacy_regressed_post_index_jobs_with_multiple_target_audits_recover_via_repair() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();

    // Cover both regressed phases (`Quiesce` and `Fence`) with multiple legacy
    // target-scoped repair audits (envelope applied + dry_run + direct legacy).
    for (agent_id, regressed_phase) in [
        ("legacy-regressed-quiesce-5850", AgentDeletionPhase::Quiesce),
        ("legacy-regressed-fence-5850", AgentDeletionPhase::Fence),
    ] {
        let child = retained_cleanup_fixture(&host, agent_id);
        let home_dir = host.agent_data_dir(agent_id);
        let tmp_checkout = home_dir.join("tmp/linked");
        fs::create_dir_all(&tmp_checkout).unwrap();
        fs::write(tmp_checkout.join(".git"), "gitdir: /tmp/external-gitdir\n").unwrap();

        let job = host
            .begin_parent_agent_deletion(&parent, agent_id, child.incarnation)
            .await
            .unwrap();
        let err = host.execute_deletion_job(job.clone()).await.unwrap_err();
        assert!(format!("{err:#}").contains("possible linked checkout"));
        assert!(host
            .runtime_db()
            .agent_states()
            .latest(agent_id)
            .unwrap()
            .is_none());

        // Simulate the legacy-version bug state: multiple target-scoped repair
        // audits written after Index, plus job regressed to Fence/Quiesce and
        // parked on `unknown_runtime_state`.
        let mut regressed = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(regressed.phase, AgentDeletionPhase::Home);
        // Home was parked after Index. Share its timestamp and let audit
        // append order distinguish the legacy events, not elapsed time.
        let parked_at = regressed.updated_at;
        let legacy_ids = [
            format!("legacy-dryrun-{agent_id}"),
            format!("legacy-apply-1-{agent_id}"),
            format!("legacy-direct-2-{agent_id}"),
        ];
        insert_legacy_target_repair_audit(
            &host,
            agent_id,
            &build_legacy_repair_audit(
                &legacy_ids[0],
                agent_id,
                &job.deletion_id,
                child.incarnation,
                AgentDeletionPhase::Home,
                "dry_run",
                parked_at,
            ),
            true,
        );
        insert_legacy_target_repair_audit(
            &host,
            agent_id,
            &build_legacy_repair_audit(
                &legacy_ids[1],
                agent_id,
                &job.deletion_id,
                child.incarnation,
                AgentDeletionPhase::Home,
                "applied",
                parked_at,
            ),
            true,
        );
        insert_legacy_target_repair_audit(
            &host,
            agent_id,
            &build_legacy_repair_audit(
                &legacy_ids[2],
                agent_id,
                &job.deletion_id,
                child.incarnation,
                regressed_phase,
                "applied",
                parked_at,
            ),
            false,
        );

        regressed.phase = regressed_phase;
        regressed.status = AgentDeletionStatus::NeedsAttention;
        regressed.failure_kind = Some(crate::types::AgentDeletionFailureKind::TerminalInvariant);
        regressed.last_error = Some("agent_cleanup_blocked: unknown_runtime_state".into());
        regressed.attempts = 3;
        regressed.updated_at = Utc::now();
        host.runtime_db()
            .agent_deletions()
            .update(&regressed)
            .unwrap();

        assert_eq!(target_repair_audit_count(&host, agent_id), 3);
        assert!(
            crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
                host.runtime_db(),
                agent_id,
            )
            .is_err(),
            "legacy target-scoped repair audits must still trip assert_private_history_cleared before repair"
        );

        // Inspect must recognize the safe recovery point (`Index`) without
        // mutating DB state.
        let inspect = host.inspect_deletion_repair(agent_id).await.unwrap();
        assert!(
            inspect.diagnostic.safe_to_repair,
            "{agent_id}: {:?}",
            inspect.diagnostic
        );
        assert_eq!(inspect.before.observed_phase, Some(regressed_phase));
        assert_eq!(
            inspect.after.observed_phase,
            Some(AgentDeletionPhase::Index)
        );
        assert_eq!(
            target_repair_audit_count(&host, agent_id),
            3,
            "inspect must remain strictly read-only"
        );

        // Apply atomically re-homes all 3 legacy repair audits to host scope,
        // verifies full private-history clearance, and recovers to `Index`.
        let apply_req = repair_request_from(&inspect, true);
        let applied = host
            .apply_deletion_repair(agent_id, "operator", &apply_req)
            .await
            .unwrap();
        assert!(applied.applied && !applied.idempotent);
        assert_eq!(applied.before.observed_phase, Some(regressed_phase));
        assert_eq!(
            applied.after.observed_phase,
            Some(AgentDeletionPhase::Index)
        );
        assert_eq!(target_repair_audit_count(&host, agent_id), 0);
        crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
            host.runtime_db(),
            agent_id,
        )
        .unwrap();

        // All 3 original audit IDs survive in host scope for traceability.
        for legacy_id in &legacy_ids {
            let migrated: i64 = host
                .runtime_db()
                .connection()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM audit_events
                     WHERE audit_event_id = ?1 AND agent_id IS NULL AND kind = 'agent_deletion_repair'",
                    [legacy_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                migrated, 1,
                "legacy audit {legacy_id} must be preserved in host scope"
            );
        }

        // Exact replay of the recovery request stays idempotent even though
        // the phase advanced from Fence/Quiesce to Index.
        let replay = host
            .apply_deletion_repair(agent_id, "operator", &apply_req)
            .await
            .unwrap();
        assert!(replay.applied && replay.idempotent);
        assert_eq!(replay.audit_id, applied.audit_id);

        // Running worker while checkout blocker is still present runs Index
        // (never bypassing remaining Index work) and STILL stops at Home's
        // linked-checkout guard (never bypassing Home protection).
        let pending = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(pending.phase, AgentDeletionPhase::Index);
        let home_err = host.execute_deletion_job(pending).await.unwrap_err();
        assert!(
            format!("{home_err:#}").contains("possible linked checkout"),
            "{agent_id}: expected Home checkout protection after Index, got {home_err:#}"
        );
        let parked_home = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(parked_home.phase, AgentDeletionPhase::Home);
        assert_eq!(parked_home.status, AgentDeletionStatus::NeedsAttention);

        // Remove the checkout blocker, re-inspect, apply, and finish to Deleted.
        fs::remove_dir_all(&tmp_checkout).unwrap();
        let inspect_home = host.inspect_deletion_repair(agent_id).await.unwrap();
        assert!(inspect_home.diagnostic.safe_to_repair);
        assert_eq!(
            inspect_home.after.observed_phase,
            Some(AgentDeletionPhase::Home)
        );
        let apply_home_req = repair_request_from(&inspect_home, true);
        host.apply_deletion_repair(agent_id, "operator", &apply_home_req)
            .await
            .unwrap();
        let pending_home = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        host.execute_deletion_job(pending_home).await.unwrap();

        let (final_id, final_job) = host.operator_agent_deletion_status(agent_id).unwrap();
        assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
        let final_job = final_job.unwrap();
        assert_eq!(final_job.deletion_id, job.deletion_id);
        assert_eq!(final_job.status, AgentDeletionStatus::Completed);
        assert!(!home_dir.exists());
        crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
            host.runtime_db(),
            agent_id,
        )
        .unwrap();
    }

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn post_purge_recovery_and_worker_fail_closed_on_missing_state_bad_proofs_residue_and_read_errors(
) {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let db = host.runtime_db();

    // 1. First admission with missing `agent_states` (no purge proof) must NOT
    //    be exempted; Quiesce fails closed with `unknown_runtime_state`.
    let missing_state_id = "first-admit-missing-state-5850";
    let missing_child = retained_cleanup_fixture(&host, missing_state_id);
    let first_job = host
        .begin_parent_agent_deletion(&parent, missing_state_id, missing_child.incarnation)
        .await
        .unwrap();
    db.connection()
        .unwrap()
        .execute(
            "DELETE FROM agent_states WHERE agent_id = ?1",
            [missing_state_id],
        )
        .unwrap();
    let first_err = host.execute_deletion_job(first_job).await.unwrap_err();
    assert!(
        format!("{first_err:#}").contains("unknown_runtime_state"),
        "missing agent_states on first admission must fail closed: {first_err:#}"
    );
    let parked_missing = db
        .agent_deletions()
        .latest_for_agent(missing_state_id)
        .unwrap()
        .unwrap();
    assert_eq!(parked_missing.phase, AgentDeletionPhase::Quiesce);
    assert_eq!(parked_missing.status, AgentDeletionStatus::NeedsAttention);
    let missing_inspect = host
        .inspect_deletion_repair(missing_state_id)
        .await
        .unwrap();
    assert!(!missing_inspect.diagnostic.safe_to_repair);

    // Helper to create a post-Index parked Home child for negative proof/residue tests.
    let setup_post_index_home_stop = |agent_id: &str| {
        let host = host.clone();
        let parent = parent.clone();
        let agent_id = agent_id.to_owned();
        async move {
            let child = retained_cleanup_fixture(&host, &agent_id);
            let tmp_checkout = host.agent_data_dir(&agent_id).join("tmp/linked");
            fs::create_dir_all(&tmp_checkout).unwrap();
            fs::write(tmp_checkout.join(".git"), "gitdir: /tmp/external-gitdir\n").unwrap();
            let job = host
                .begin_parent_agent_deletion(&parent, &agent_id, child.incarnation)
                .await
                .unwrap();
            assert!(host.execute_deletion_job(job.clone()).await.is_err());
            fs::remove_dir_all(&tmp_checkout).unwrap();
            (child, job)
        }
    };

    // 2. Cross-incarnation proof, `purge_started` (incomplete), and corrupt proof
    //    must all block repair AND park worker at Home without rewinding.
    for (agent_id, proof_json, expected_blocker) in [
        (
            "bad-proof-incarnation-5850",
            r#"{"incarnation":99,"settled":true,"purged":true}"#,
            "cleanup_proof_incarnation_mismatch",
        ),
        (
            "bad-proof-purge-started-5850",
            r#"{"incarnation":1,"settled":true,"purged":false,"purge_started":true}"#,
            "private_history_purge_incomplete",
        ),
        (
            "bad-proof-unpurged-5850",
            r#"{"incarnation":1,"settled":true,"purged":false}"#,
            "private_history_purge_incomplete",
        ),
        (
            "bad-proof-corrupt-5850",
            "{not-valid-json",
            "cleanup_proof_unreadable",
        ),
    ] {
        let (_child, _job) = setup_post_index_home_stop(agent_id).await;
        db.connection()
            .unwrap()
            .execute(
                "UPDATE runtime_metadata SET value = ?1 WHERE key = ?2",
                rusqlite::params![proof_json, format!("agent_deletion_cleanup:{agent_id}")],
            )
            .unwrap();
        let inspect = host.inspect_deletion_repair(agent_id).await.unwrap();
        assert!(
            !inspect.diagnostic.safe_to_repair,
            "{agent_id} must not be repairable"
        );
        assert!(
            inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == expected_blocker),
            "{agent_id}: expected blocker {expected_blocker}, got {:?}",
            inspect.diagnostic.blockers
        );
        let apply_req = repair_request_from(&inspect, true);
        assert!(matches!(
            host.apply_deletion_repair(agent_id, "operator", &apply_req)
                .await,
            Err(PublicAgentError::DeletionRepairBlocked { .. })
        ));

        // Even if the job is Pending at Home, worker must park at Home instead
        // of rewinding to Fence/Quiesce or skipping Index.
        let mut pending = db
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        pending.status = AgentDeletionStatus::Pending;
        db.agent_deletions().update(&pending).unwrap();
        assert!(host.execute_deletion_job(pending).await.is_err());
        let after = db
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            after.phase,
            AgentDeletionPhase::Home,
            "{agent_id}: worker must not rewind bad proof back to Fence/Quiesce"
        );
        assert_eq!(after.status, AgentDeletionStatus::NeedsAttention);
    }

    // 3. Non-audit private residue (even alongside a valid legacy repair audit)
    //    must block repair without re-homing the legacy audit and park worker
    //    at Home without rewinding.
    let non_audit_id = "non-audit-residue-5850";
    let (non_audit_child, non_audit_job) = setup_post_index_home_stop(non_audit_id).await;
    insert_legacy_target_repair_audit(
        &host,
        non_audit_id,
        &build_legacy_repair_audit(
            "legacy-valid-alongside-bootstrap",
            non_audit_id,
            &non_audit_job.deletion_id,
            non_audit_child.incarnation,
            AgentDeletionPhase::Home,
            "applied",
            Utc::now() + chrono::Duration::milliseconds(10),
        ),
        true,
    );
    db.agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(non_audit_id))
        .unwrap();
    let non_audit_inspect = host.inspect_deletion_repair(non_audit_id).await.unwrap();
    assert!(!non_audit_inspect.diagnostic.safe_to_repair);
    assert!(
        non_audit_inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "private_history_residue:agent_bootstraps"),
        "got blockers: {:?}",
        non_audit_inspect.diagnostic.blockers
    );
    let non_audit_req = repair_request_from(&non_audit_inspect, true);
    assert!(matches!(
        host.apply_deletion_repair(non_audit_id, "operator", &non_audit_req)
            .await,
        Err(PublicAgentError::DeletionRepairBlocked { .. })
    ));
    assert_eq!(
        target_repair_audit_count(&host, non_audit_id),
        1,
        "blocked repair must not migrate legacy repair audit rows"
    );

    let mut non_audit_pending = db
        .agent_deletions()
        .latest_for_agent(non_audit_id)
        .unwrap()
        .unwrap();
    non_audit_pending.status = AgentDeletionStatus::Pending;
    db.agent_deletions().update(&non_audit_pending).unwrap();
    assert!(host.execute_deletion_job(non_audit_pending).await.is_err());
    let non_audit_after = db
        .agent_deletions()
        .latest_for_agent(non_audit_id)
        .unwrap()
        .unwrap();
    assert_eq!(non_audit_after.phase, AgentDeletionPhase::Home);
    assert_eq!(non_audit_after.status, AgentDeletionStatus::NeedsAttention);

    // 4. Unproven / foreign-job / wrong-incarnation / non-repair audit rows
    //    must never be exempted or migrated.
    for (agent_id, bad_kind) in [
        ("unproven-audit-kind-5850", "non_repair_kind"),
        ("unproven-audit-job-5850", "wrong_job"),
        ("unproven-audit-incarnation-5850", "wrong_incarnation"),
        ("unproven-audit-corrupt-5850", "malformed_json"),
    ] {
        let (child, job) = setup_post_index_home_stop(agent_id).await;
        match bad_kind {
            "non_repair_kind" => {
                db.audit_events()
                    .append(
                        Some(agent_id),
                        &holon_domain::AuditEvent::legacy(
                            "agent_heartbeat",
                            serde_json::json!({"seq": 1}),
                        ),
                    )
                    .unwrap();
            }
            "wrong_job" => {
                insert_legacy_target_repair_audit(
                    &host,
                    agent_id,
                    &build_legacy_repair_audit(
                        &format!("wrong-job-{agent_id}"),
                        agent_id,
                        "other-deletion-id",
                        child.incarnation,
                        AgentDeletionPhase::Home,
                        "applied",
                        Utc::now() + chrono::Duration::milliseconds(10),
                    ),
                    true,
                );
            }
            "wrong_incarnation" => {
                insert_legacy_target_repair_audit(
                    &host,
                    agent_id,
                    &build_legacy_repair_audit(
                        &format!("wrong-inc-{agent_id}"),
                        agent_id,
                        &job.deletion_id,
                        child.incarnation + 1,
                        AgentDeletionPhase::Home,
                        "applied",
                        Utc::now() + chrono::Duration::milliseconds(10),
                    ),
                    true,
                );
            }
            "malformed_json" => {
                db.connection()
                    .unwrap()
                    .execute(
                        "INSERT INTO audit_events (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
                         VALUES (?1, 1, ?2, 'agent_deletion_repair', ?3, '{bad-json')",
                        rusqlite::params![format!("bad-json-{agent_id}"), agent_id, Utc::now().to_rfc3339()],
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let inspect = host.inspect_deletion_repair(agent_id).await.unwrap();
        assert!(!inspect.diagnostic.safe_to_repair, "{agent_id} must block");
        assert!(
            inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == "unproven_private_audit_residue"),
            "{agent_id}: expected unproven_private_audit_residue, got {:?}",
            inspect.diagnostic.blockers
        );
        let apply_req = repair_request_from(&inspect, true);
        assert!(matches!(
            host.apply_deletion_repair(agent_id, "operator", &apply_req)
                .await,
            Err(PublicAgentError::DeletionRepairBlocked { .. })
        ));
    }

    // 4b. Unsettled / active execution (e.g. open turn record) on a post-Index
    //     job must never be exempted, and regressed Quiesce jobs with
    //     `purge_started` (incomplete) or wrong-incarnation proof must stay blocked.
    let active_exec_id = "unsettled-exec-post-index-5850";
    let (_active_child, _active_job) = setup_post_index_home_stop(active_exec_id).await;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records (turn_id, turn_index, agent_id, created_at, payload_json)
             VALUES ('turn-open-5850', 1, ?1, ?2, '{}')",
            rusqlite::params![active_exec_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })
    .unwrap();
    let active_inspect = host.inspect_deletion_repair(active_exec_id).await.unwrap();
    assert!(!active_inspect.diagnostic.safe_to_repair);
    assert!(
        active_inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "unsettled_execution"),
        "expected unsettled_execution blocker, got {:?}",
        active_inspect.diagnostic.blockers
    );
    let active_req = repair_request_from(&active_inspect, true);
    assert!(matches!(
        host.apply_deletion_repair(active_exec_id, "operator", &active_req)
            .await,
        Err(PublicAgentError::DeletionRepairBlocked { .. })
    ));

    for (agent_id, proof_json, expected_blocker) in [
        (
            "regressed-quiesce-purge-started-5850",
            r#"{"incarnation":1,"settled":true,"purged":false,"purge_started":true}"#,
            "private_history_purge_incomplete",
        ),
        (
            "regressed-quiesce-wrong-incarnation-5850",
            r#"{"incarnation":99,"settled":true,"purged":true}"#,
            "cleanup_proof_incarnation_mismatch",
        ),
    ] {
        let (_child, _job) = setup_post_index_home_stop(agent_id).await;
        db.connection()
            .unwrap()
            .execute(
                "UPDATE runtime_metadata SET value = ?1 WHERE key = ?2",
                rusqlite::params![proof_json, format!("agent_deletion_cleanup:{agent_id}")],
            )
            .unwrap();
        let mut regressed = db
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        regressed.phase = AgentDeletionPhase::Quiesce;
        regressed.status = AgentDeletionStatus::NeedsAttention;
        db.agent_deletions().update(&regressed).unwrap();
        let inspect = host.inspect_deletion_repair(agent_id).await.unwrap();
        assert!(!inspect.diagnostic.safe_to_repair, "{agent_id} must block");
        assert!(
            inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == expected_blocker),
            "{agent_id}: expected {expected_blocker}, got {:?}",
            inspect.diagnostic.blockers
        );
        // Post-irreversible abandon must still be rejected on regressed jobs.
        let abandon_err = host
            .resolve_agent_deletion(
                agent_id,
                crate::types::AgentDeletionResolution::Abandon,
                "operator",
            )
            .await
            .unwrap_err();
        assert!(
            format!("{abandon_err:#}").contains("irreversible"),
            "{agent_id}: expected irreversible abandon rejection, got {abandon_err:#}"
        );
    }

    // 4c. Regression: normal DeleteAgentData deletion and CleanupRepair
    //     re-purge of residue after completed deletion still converge cleanly.
    let normal_id = "normal-delete-and-cleanup-repair-5850";
    host.create_public_named_agent(normal_id, None, None, None)
        .await
        .unwrap();
    let (_, normal_job, _) = host
        .begin_public_agent_deletion(normal_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(normal_job).await.unwrap();
    assert_eq!(
        host.agent_identity_record(normal_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(db, normal_id)
        .unwrap();
    db.agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(normal_id))
        .unwrap();
    let scan = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert!(scan.created >= 1);
    let cleanup_repair_job = db
        .agent_deletions()
        .latest_for_agent(normal_id)
        .unwrap()
        .unwrap();
    assert_eq!(cleanup_repair_job.mode, AgentDeletionMode::CleanupRepair);
    host.execute_deletion_job(cleanup_repair_job).await.unwrap();
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent(normal_id)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::Completed
    );
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(db, normal_id)
        .unwrap();

    // 4d. Audit append write failure must roll back the entire repair
    //     transaction atomically (identity, job, and legacy target-scoped
    //     repair audits remain completely unchanged).
    let audit_fail_id = "audit-write-fail-5850";
    let (audit_fail_child, audit_fail_job) = setup_post_index_home_stop(audit_fail_id).await;
    insert_legacy_target_repair_audit(
        &host,
        audit_fail_id,
        &build_legacy_repair_audit(
            "legacy-rollback-audit-5850",
            audit_fail_id,
            &audit_fail_job.deletion_id,
            audit_fail_child.incarnation,
            AgentDeletionPhase::Home,
            "applied",
            Utc::now() + chrono::Duration::milliseconds(10),
        ),
        true,
    );
    let audit_fail_inspect = host.inspect_deletion_repair(audit_fail_id).await.unwrap();
    assert!(audit_fail_inspect.diagnostic.safe_to_repair);
    let audit_fail_req = repair_request_from(&audit_fail_inspect, true);
    db.connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_repair_audit_insert
             BEFORE INSERT ON audit_events
             WHEN NEW.kind = 'agent_deletion_repair' AND NEW.agent_id IS NULL
             BEGIN
               SELECT RAISE(ABORT, 'simulated repair audit write failure');
             END;",
        )
        .unwrap();
    let audit_write_err = host
        .apply_deletion_repair(audit_fail_id, "operator", &audit_fail_req)
        .await
        .expect_err("audit append write failure must fail closed and roll back repair");
    assert!(
        matches!(audit_write_err, PublicAgentError::Runtime(_)),
        "expected Runtime error on audit append failure, got {audit_write_err:?}"
    );
    db.connection()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_repair_audit_insert;")
        .unwrap();
    let after_rollback_job = db
        .agent_deletions()
        .latest_for_agent(audit_fail_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        after_rollback_job.status,
        AgentDeletionStatus::NeedsAttention
    );
    assert_eq!(after_rollback_job.phase, AgentDeletionPhase::Home);
    assert_eq!(
        target_repair_audit_count(&host, audit_fail_id),
        1,
        "audit append failure must roll back legacy audit re-homing as well"
    );

    // 5. Storage read failure during private-history verification must propagate
    //    as an error (never exempting or rewinding Home -> Fence/Quiesce).
    let (_read_home, read_host) = test_host();
    let read_parent = read_host.default_runtime().await.unwrap();
    let read_agent = "read-failure-5850";
    let read_child = retained_cleanup_fixture(&read_host, read_agent);
    let read_checkout = read_host.agent_data_dir(read_agent).join("tmp/linked");
    fs::create_dir_all(&read_checkout).unwrap();
    fs::write(read_checkout.join(".git"), "gitdir: /tmp/external-gitdir\n").unwrap();
    let read_job = read_host
        .begin_parent_agent_deletion(&read_parent, read_agent, read_child.incarnation)
        .await
        .unwrap();
    assert!(read_host.execute_deletion_job(read_job).await.is_err());
    fs::remove_dir_all(&read_checkout).unwrap();

    // Drop an unconditionally queried cleanup table to trigger a genuine
    // rusqlite read failure during private-history verification.
    read_host
        .runtime_db()
        .connection()
        .unwrap()
        .execute("DROP TABLE subagent_cleanup_outbox", [])
        .unwrap();
    assert!(
        matches!(
            read_host.inspect_deletion_repair(read_agent).await,
            Err(PublicAgentError::Runtime(_))
        ),
        "SQLite read failure must surface as Runtime error, never safe_to_repair"
    );
    let mut read_pending = read_host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(read_agent)
        .unwrap()
        .unwrap();
    read_pending.status = AgentDeletionStatus::Pending;
    read_host
        .runtime_db()
        .agent_deletions()
        .update(&read_pending)
        .unwrap();
    assert!(read_host.execute_deletion_job(read_pending).await.is_err());
    let read_after = read_host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(read_agent)
        .unwrap()
        .unwrap();
    assert_eq!(
        read_after.phase,
        AgentDeletionPhase::Home,
        "read failure must preserve Home phase rather than rewinding to Fence/Quiesce"
    );
    assert_eq!(
        read_after.status,
        AgentDeletionStatus::RetryableFailed,
        "transient storage read failure must remain retryable"
    );

    read_host.shutdown().await.unwrap();
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn parent_cleanup_quiesce_budget_exhausted_guidance_matches_control_plane_admission() {
    use crate::types::{
        AgentDeletionFailureKind, AgentDeletionRequiredInput, AgentDeletionResolution,
        AgentForceDeleteAudit, ForceDeleteDispositionSummary,
    };

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let parent = host.default_runtime().await.unwrap();
    let now = Utc::now();

    // Case 1: Normal parent_cleanup + phase=quiesce + status=needs_attention +
    // retry_budget_exhausted (unknown_runtime_state) after completed post-purge
    // cleanup (exact 0.64.0 production case, even when a pre-upgrade row
    // persisted `required_input = retry_quarantined`).
    let repairable_agent = "parent-cleanup-quiesce-repairable";
    let repairable_id = retained_cleanup_fixture(&host, repairable_agent);
    let tmp_checkout = host.agent_data_dir(repairable_agent).join("tmp/linked");
    fs::create_dir_all(&tmp_checkout).unwrap();
    fs::write(tmp_checkout.join(".git"), "gitdir: /tmp/external-gitdir\n").unwrap();
    let job = host
        .begin_parent_agent_deletion(&parent, repairable_agent, repairable_id.incarnation)
        .await
        .unwrap();
    assert!(host.execute_deletion_job(job.clone()).await.is_err());
    fs::remove_dir_all(&tmp_checkout).unwrap();

    let mut repairable_job = db
        .agent_deletions()
        .latest_for_agent(repairable_agent)
        .unwrap()
        .unwrap();
    repairable_job.mode = AgentDeletionMode::ParentCleanup;
    repairable_job.status = AgentDeletionStatus::NeedsAttention;
    repairable_job.phase = AgentDeletionPhase::Quiesce;
    repairable_job.attempts = 52;
    repairable_job.failure_kind = Some(AgentDeletionFailureKind::RetryBudgetExhausted);
    repairable_job.required_input = Some(AgentDeletionRequiredInput::RetryQuarantined);
    repairable_job.last_error = Some("agent_cleanup_blocked: unknown_runtime_state".into());
    db.agent_deletions().update(&repairable_job).unwrap();

    // List, single-record detail, and per-agent status all report RepairReconcile
    // (never RetryQuarantined) without mutating the persisted DB row on read.
    let listed = host.operator_agent_deletions_needing_attention().unwrap();
    let listed_job = listed
        .iter()
        .find(|j| j.deletion_id == repairable_job.deletion_id)
        .expect("repairable parent_cleanup job must appear in needs_attention list");
    assert_eq!(
        listed_job.required_input,
        Some(AgentDeletionRequiredInput::RepairReconcile)
    );
    let record = db
        .agent_deletions()
        .record_by_deletion_id(&repairable_job.deletion_id)
        .unwrap()
        .expect("single deletion record must exist");
    assert_eq!(
        record.job.as_ref().unwrap().required_input,
        Some(AgentDeletionRequiredInput::RepairReconcile)
    );
    let (_, status_job) = host
        .operator_agent_deletion_status(repairable_agent)
        .unwrap();
    assert_eq!(
        status_job.as_ref().unwrap().required_input,
        Some(AgentDeletionRequiredInput::RepairReconcile)
    );

    // Control plane rejects force-only retry-quarantined and post-boundary abandon,
    // and accepts the suggested deletion-repair path.
    assert!(
        host.resolve_agent_deletion(
            repairable_agent,
            AgentDeletionResolution::RetryQuarantined {
                incarnation: repairable_id.incarnation,
                deletion_id: repairable_job.deletion_id.clone(),
            },
            "operator",
        )
        .await
        .is_err(),
        "force-only retry-quarantined must reject non-force parent_cleanup NeedsAttention job"
    );
    assert!(
        host.resolve_agent_deletion(
            repairable_agent,
            AgentDeletionResolution::Abandon,
            "operator",
        )
        .await
        .is_err(),
        "abandon must reject job after irreversible private history cleanup started"
    );
    let inspect = host
        .inspect_deletion_repair(repairable_agent)
        .await
        .unwrap();
    assert!(
        inspect.diagnostic.safe_to_repair,
        "expected safe_to_repair=true, blockers={:?}",
        inspect.diagnostic.blockers
    );
    assert_eq!(
        inspect.diagnostic.next_action,
        AgentDeletionRepairNextAction::RepairReconcile
    );
    assert_eq!(
        inspect.before.deletion_status,
        Some(AgentDeletionStatus::NeedsAttention)
    );
    assert_eq!(
        inspect.after.deletion_status,
        Some(AgentDeletionStatus::Pending)
    );
    let applied = host
        .apply_deletion_repair(
            repairable_agent,
            "operator",
            &repair_request_from(&inspect, true),
        )
        .await
        .unwrap();
    assert!(applied.applied);
    assert_eq!(
        applied.after.deletion_status,
        Some(AgentDeletionStatus::Pending)
    );

    // Case 2: Normal parent_cleanup + phase=quiesce + retry_budget_exhausted BEFORE
    // irreversible cleanup started (only reversible settlement proof, no purge).
    // Must guide to AbandonDecision, and abandon succeeds.
    let abandonable_agent = "parent-cleanup-quiesce-abandonable";
    let mut abandonable_id = seed_ephemeral_limbo_child(&host, abandonable_agent, 2);
    abandonable_id.status = AgentRegistryStatus::Deleting;
    abandonable_id.revision = abandonable_id.revision.saturating_add(1);
    host.append_agent_identity(&abandonable_id).unwrap();

    let mut abandonable_job = insert_deletion_job(
        &host,
        abandonable_agent,
        "del-pc-quiesce-abandonable",
        AgentDeletionStatus::NeedsAttention,
        AgentDeletionPhase::Quiesce,
        abandonable_id.revision,
        52,
    );
    abandonable_job.mode = AgentDeletionMode::ParentCleanup;
    abandonable_job.requested_by = "agent:parent".into();
    abandonable_job.failure_kind = Some(AgentDeletionFailureKind::RetryBudgetExhausted);
    abandonable_job.required_input = Some(AgentDeletionRequiredInput::RetryQuarantined);
    abandonable_job.last_error = Some("agent_cleanup_blocked: unknown_runtime_state".into());
    db.agent_deletions().update(&abandonable_job).unwrap();
    db.transaction(|tx| {
        // Reversible settlement proof (neither `purge_started` nor `purged`).
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![
                format!("agent_deletion_cleanup:{abandonable_agent}"),
                serde_json::json!({
                    "incarnation": abandonable_id.incarnation,
                    "settled": true,
                    "purged": false,
                    "purge_started": false
                })
                .to_string(),
                now.to_rfc3339(),
            ],
        )?;
        Ok(())
    })
    .unwrap();

    let listed = host.operator_agent_deletions_needing_attention().unwrap();
    let listed_abandonable = listed
        .iter()
        .find(|j| j.deletion_id == abandonable_job.deletion_id)
        .unwrap();
    assert_eq!(
        listed_abandonable.required_input,
        Some(AgentDeletionRequiredInput::AbandonDecision)
    );
    let record_abandonable = db
        .agent_deletions()
        .record_by_deletion_id(&abandonable_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        record_abandonable.job.as_ref().unwrap().required_input,
        Some(AgentDeletionRequiredInput::AbandonDecision)
    );
    let (abandoned_id, abandoned_job, _) = host
        .resolve_agent_deletion(
            abandonable_agent,
            AgentDeletionResolution::Abandon,
            "operator",
        )
        .await
        .expect("pre-irreversible parent_cleanup job must accept abandon");
    assert_eq!(abandoned_id.status, AgentRegistryStatus::Active);
    assert_eq!(abandoned_job.status, AgentDeletionStatus::Abandoned);

    // Case 3: Post-irreversible parent_cleanup + phase=quiesce with incomplete purge
    // (`purge_started=true, purged=false`) and unsettled handoff: neither abandon nor
    // deletion-repair apply is admitted; list, single detail, and repair dry-run agree
    // on ManualIntervention with explicit blockers.
    let blocked_agent = "parent-cleanup-quiesce-blocked";
    let mut blocked_id = seed_ephemeral_limbo_child(&host, blocked_agent, 2);
    blocked_id.status = AgentRegistryStatus::Deleting;
    blocked_id.revision = blocked_id.revision.saturating_add(1);
    host.append_agent_identity(&blocked_id).unwrap();

    let mut blocked_job = insert_deletion_job(
        &host,
        blocked_agent,
        "del-pc-quiesce-blocked",
        AgentDeletionStatus::NeedsAttention,
        AgentDeletionPhase::Quiesce,
        blocked_id.revision,
        52,
    );
    blocked_job.mode = AgentDeletionMode::ParentCleanup;
    blocked_job.failure_kind = Some(AgentDeletionFailureKind::RetryBudgetExhausted);
    blocked_job.required_input = Some(AgentDeletionRequiredInput::RetryQuarantined);
    blocked_job.last_error = Some("agent_cleanup_blocked: unknown_runtime_state".into());
    db.agent_deletions().update(&blocked_job).unwrap();
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![
                format!("agent_deletion_cleanup:{blocked_agent}"),
                serde_json::json!({
                    "incarnation": blocked_id.incarnation,
                    "settled": true,
                    "purged": false,
                    "purge_started": true
                })
                .to_string(),
                now.to_rfc3339(),
            ],
        )?;
        Ok(())
    })
    .unwrap();

    let blocked_record = db
        .agent_deletions()
        .record_by_deletion_id(&blocked_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        blocked_record.job.as_ref().unwrap().required_input,
        Some(AgentDeletionRequiredInput::ManualIntervention)
    );
    let blocked_inspect = host.inspect_deletion_repair(blocked_agent).await.unwrap();
    assert!(!blocked_inspect.diagnostic.safe_to_repair);
    assert_eq!(
        blocked_inspect.diagnostic.verdict,
        AgentDeletionRepairVerdict::BlockedWorkspaceHandoff
    );
    assert_eq!(
        blocked_inspect.diagnostic.next_action,
        AgentDeletionRepairNextAction::ManualIntervention
    );
    assert!(blocked_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "workspace_handoff_unsettled"));
    assert!(blocked_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "private_history_purge_incomplete"));

    // Case 4: Truly quarantined force-delete job past the irreversible boundary must
    // keep RetryQuarantined guidance and still be accepted by retry-quarantined.
    let force_agent = "force-delete-quarantined-home";
    let mut force_id = seed_ephemeral_limbo_child(&host, force_agent, 2);
    force_id.status = AgentRegistryStatus::Deleting;
    force_id.revision = force_id.revision.saturating_add(1);
    host.append_agent_identity(&force_id).unwrap();

    let mut force_job = insert_deletion_job(
        &host,
        force_agent,
        "del-force-quarantined-home",
        AgentDeletionStatus::Pending,
        AgentDeletionPhase::Home,
        force_id.revision,
        DELETION_MAX_ATTEMPTS,
    );
    force_job.force_delete_audit = Some(AgentForceDeleteAudit {
        command_leases: Default::default(),
        event_kind: "agent_force_delete_committed".into(),
        deletion_id: force_job.deletion_id.clone(),
        control_principal: "operator".into(),
        declared_caller_agent_id: None,
        target_agent_id: force_agent.into(),
        target_incarnation: force_id.incarnation,
        reason: "quarantine recovery check".into(),
        requested_at: now,
        original_sleeping_until: None,
        cascade_supervised_children: false,
        cascade_descendants: Vec::new(),
        disposition_summary: ForceDeleteDispositionSummary::default(),
    });
    force_job.quarantine_force_delete_with_cleanup_state(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "home removal failed".into(),
        now,
        None,
        true,
    );
    db.agent_deletions().update(&force_job).unwrap();

    let force_listed = host.operator_agent_deletions_needing_attention().unwrap();
    let force_listed_job = force_listed
        .iter()
        .find(|j| j.deletion_id == force_job.deletion_id)
        .unwrap();
    assert_eq!(
        force_listed_job.required_input,
        Some(AgentDeletionRequiredInput::RetryQuarantined)
    );
    let force_record = db
        .agent_deletions()
        .record_by_deletion_id(&force_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        force_record.job.as_ref().unwrap().required_input,
        Some(AgentDeletionRequiredInput::RetryQuarantined)
    );
    let (_, retried_job, _) = host
        .resolve_agent_deletion(
            force_agent,
            AgentDeletionResolution::RetryQuarantined {
                incarnation: force_id.incarnation,
                deletion_id: force_job.deletion_id.clone(),
            },
            "operator",
        )
        .await
        .expect("truly quarantined force-delete job must still accept retry-quarantined");
    assert_eq!(retried_job.status, AgentDeletionStatus::Pending);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleted_cleanup_repair_finalize_diagnostics_explain_missing_proof_and_residue() {
    use crate::types::{AgentDeletionFailureKind, AgentDeletionRequiredInput};

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let now = Utc::now();

    let seed_deleted_tombstone = |agent_id: &str| {
        let mut identity = AgentIdentityRecord::new(
            agent_id,
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some("parent".into()),
            Some(format!("task:spawn:{agent_id}")),
        );
        identity.durability = Some(AgentDurability::Ephemeral);
        identity.incarnation = 1;
        identity.status = AgentRegistryStatus::Deleted;
        identity.deleted_at = Some(now);
        host.append_agent_identity(&identity).unwrap();
        db.transaction(|tx| {
            tx.execute(
                "DELETE FROM agent_episode_continuity WHERE agent_id = ?1",
                [agent_id],
            )?;
            tx.execute(
                "DELETE FROM episode_continuity_seeds WHERE agent_id = ?1",
                [agent_id],
            )?;
            Ok(())
        })
        .unwrap();
        identity
    };

    // 1. Deleted + cleanup_repair stalled at Finalize with MISSING private history proof
    //    (even when persisted row carried legacy `required_input = repair_reconcile`).
    let missing_proof_agent = "deleted-finalize-missing-proof";
    let missing_proof_id = seed_deleted_tombstone(missing_proof_agent);

    let mut missing_proof_job = insert_deletion_job(
        &host,
        missing_proof_agent,
        "del-cleanup-repair-missing-proof",
        AgentDeletionStatus::NeedsAttention,
        AgentDeletionPhase::Finalize,
        missing_proof_id.revision,
        1,
    );
    missing_proof_job.mode = AgentDeletionMode::CleanupRepair;
    missing_proof_job.requested_by = "legacy_residue_scanner".into();
    missing_proof_job.failure_kind = Some(AgentDeletionFailureKind::TerminalInvariant);
    missing_proof_job.required_input = Some(AgentDeletionRequiredInput::RepairReconcile);
    missing_proof_job.last_error = Some("private history cleanup proof is missing".into());
    db.agent_deletions().update(&missing_proof_job).unwrap();

    // List, single detail, and per-agent status reconcile to ManualIntervention without writes.
    let listed = host.operator_agent_deletions_needing_attention().unwrap();
    assert_eq!(
        listed
            .iter()
            .find(|j| j.deletion_id == missing_proof_job.deletion_id)
            .unwrap()
            .required_input,
        Some(AgentDeletionRequiredInput::ManualIntervention)
    );
    let detail = db
        .agent_deletions()
        .record_by_deletion_id(&missing_proof_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        detail.job.as_ref().unwrap().required_input,
        Some(AgentDeletionRequiredInput::ManualIntervention)
    );
    let (_, status_job) = host
        .operator_agent_deletion_status(missing_proof_agent)
        .unwrap();
    assert_eq!(
        status_job.unwrap().required_input,
        Some(AgentDeletionRequiredInput::ManualIntervention)
    );

    // Dry-run inspect recognizes a clean 0-row missing-proof Deleted tombstone
    // (including orphan/derived provider_recovery_requests residue) as eligible
    // for FinishDeletedCleanup instead of stranding it in ManualIntervention.
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO provider_recovery_episodes (
                episode_key, binding_json, budget_kind, revision, epoch, state,
                request_count, total_requests, candidate_cursor, failed_epochs,
                side_effect_boundary, opened_at, updated_at
             ) VALUES ('ep-missing-proof', json_object('agent_id', ?1), 'network', 1, 1, 'resolved',
                       1, 1, 0, 0, 0, ?2, ?2)",
            rusqlite::params![missing_proof_agent, now.to_rfc3339()],
        )?;
        tx.execute(
            "INSERT INTO provider_recovery_requests (
                request_id, episode_key, epoch, revision, scopes_json, outcome,
                failed_scope_json, dispatched_at, settled_at
             ) VALUES ('req-missing-proof', 'ep-missing-proof', 1, 1, '[]', 'available_response',
                       NULL, ?1, ?1)",
            rusqlite::params![now.to_rfc3339()],
        )?;
        Ok(())
    })
    .unwrap();

    let inspect_missing = host
        .inspect_deletion_repair(missing_proof_agent)
        .await
        .expect("Deleted + cleanup_repair Finalize missing proof must return read-only diagnostic");
    assert!(inspect_missing.dry_run && !inspect_missing.applied);
    assert!(
        inspect_missing.diagnostic.safe_to_repair,
        "blockers={:?}",
        inspect_missing.diagnostic.blockers
    );
    assert_eq!(
        inspect_missing.diagnostic.next_action,
        AgentDeletionRepairNextAction::FinishDeletedCleanup
    );
    assert!(inspect_missing
        .diagnostic
        .confirmation_token
        .as_deref()
        .is_some_and(|t| t.starts_with("deleted_cleanup_repair:")));

    // Apply sweeps derived provider_recovery_* residue, mints verified CleanupProof,
    // and converges the job to Completed.
    let applied_missing = host
        .apply_deletion_repair(
            missing_proof_agent,
            "operator",
            &repair_request_from(&inspect_missing, true),
        )
        .await
        .expect("apply must converge clean missing-proof tombstone to Completed");
    assert!(applied_missing.applied && !applied_missing.dry_run);
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent(missing_proof_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::Completed
    );
    assert_eq!(repair_audit_count(&host, missing_proof_agent), 1);

    // 2. Deleted + cleanup_repair stalled at Finalize with RESIDUAL private history
    //    (proof exists for current incarnation, but residual message row remains).
    let residue_agent = "deleted-finalize-residual-history";
    let residue_id = seed_deleted_tombstone(residue_agent);

    let mut residue_job = insert_deletion_job(
        &host,
        residue_agent,
        "del-cleanup-repair-residue",
        AgentDeletionStatus::NeedsAttention,
        AgentDeletionPhase::Finalize,
        residue_id.revision,
        1,
    );
    residue_job.mode = AgentDeletionMode::CleanupRepair;
    residue_job.requested_by = "legacy_residue_scanner".into();
    residue_job.failure_kind = Some(AgentDeletionFailureKind::TerminalInvariant);
    residue_job.required_input = Some(AgentDeletionRequiredInput::RepairReconcile);
    residue_job.last_error = Some("private history remains in messages".into());
    db.agent_deletions().update(&residue_job).unwrap();
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![
                format!("agent_deletion_cleanup:{residue_agent}"),
                serde_json::json!({
                    "incarnation": residue_id.incarnation,
                    "settled": true,
                    "purged": true,
                    "purge_started": false
                })
                .to_string(),
                now.to_rfc3339(),
            ],
        )?;
        let mut msg = MessageEnvelope::new(
            residue_agent,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "residual history".into(),
            },
        );
        msg.id = "msg-deleted-residue-1".into();
        msg.created_at = now;
        tx.execute(
            "INSERT INTO messages (
                evidence_id, message_id, agent_id, created_at, kind, payload_json,
                identity_incarnation, input_evidence_revision
             ) VALUES (?1, ?1, ?2, ?3, 'operator_prompt', ?4, ?5, 1)",
            rusqlite::params![
                &msg.id,
                residue_agent,
                now.to_rfc3339(),
                serde_json::to_string(&msg)?,
                residue_id.incarnation,
            ],
        )?;
        Ok(())
    })
    .unwrap();

    let inspect_residue = host
        .inspect_deletion_repair(residue_agent)
        .await
        .expect("Deleted + cleanup_repair Finalize residue must return read-only diagnostic");
    assert!(inspect_residue.dry_run && !inspect_residue.applied);
    assert!(!inspect_residue.diagnostic.safe_to_repair);
    assert_eq!(
        inspect_residue.diagnostic.verdict,
        AgentDeletionRepairVerdict::ManualIntervention
    );
    assert_eq!(
        inspect_residue.diagnostic.next_action,
        AgentDeletionRepairNextAction::ManualIntervention
    );
    assert!(inspect_residue
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "identity_already_deleted"));
    assert!(
        inspect_residue
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "private_history_residue:messages"),
        "expected private_history_residue:messages blocker, got {:?}",
        inspect_residue.diagnostic.blockers
    );
    assert!(
        !inspect_residue
            .diagnostic
            .missing_evidence
            .iter()
            .any(|m| m == "private_history_cleanup_proof_missing"),
        "residual history case with valid proof must not falsely claim proof is missing"
    );

    let apply_residue_err = host
        .apply_deletion_repair(
            residue_agent,
            "operator",
            &repair_request_from(&inspect_residue, true),
        )
        .await
        .expect_err("apply must fail closed on Deleted cleanup_repair residue");
    match apply_residue_err {
        PublicAgentError::DeletionRepairBlocked { blockers, .. } => {
            assert!(blockers
                .iter()
                .any(|b| b == "private_history_residue:messages"));
        }
        other => panic!("expected DeletionRepairBlocked, got {other:?}"),
    }
    assert_eq!(
        host.agent_identity_record(residue_agent)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(repair_audit_count(&host, residue_agent), 0);

    // 3. Normal Completed Deleted identity still returns not_in_historical_limbo.
    let completed_agent = "deleted-completed-tombstone";
    let completed_id = seed_deleted_tombstone(completed_agent);
    insert_deletion_job(
        &host,
        completed_agent,
        "del-completed-tombstone",
        AgentDeletionStatus::Completed,
        AgentDeletionPhase::Finalize,
        completed_id.revision,
        1,
    );
    match host.inspect_deletion_repair(completed_agent).await {
        Err(PublicAgentError::DeletionRepairBlocked { blockers, .. }) => {
            assert!(blockers.iter().any(|b| b == "not_in_historical_limbo"));
        }
        other => panic!("expected not_in_historical_limbo for completed tombstone, got {other:?}"),
    }

    host.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// #6007: `Deleted` tombstone + `cleanup_repair` stalled at `Finalize` with a
// missing proof and sealed-ID projections.
// ---------------------------------------------------------------------------

fn seed_deleted_with_cursor(
    host: &RuntimeHost,
    agent_id: &str,
    incarnation: u64,
) -> AgentIdentityRecord {
    let now = Utc::now();
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent".into()),
        Some(format!("task:spawn:{agent_id}")),
    );
    identity.durability = Some(AgentDurability::Ephemeral);
    identity.incarnation = incarnation;
    identity.status = AgentRegistryStatus::Deleted;
    identity.deleted_at = Some(now);
    host.append_agent_identity(&identity).unwrap();
    let db = host.runtime_db();
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_episode_continuity WHERE agent_id = ?1",
            [agent_id],
        )?;
        tx.execute(
            "DELETE FROM episode_continuity_seeds WHERE agent_id = ?1",
            [agent_id],
        )?;
        tx.execute(
            "INSERT INTO agent_brief_read_cursors
               (principal_id, visibility_scope_id, agent_id, event_log_epoch,
                read_through_event_seq, revision, updated_at)
             VALUES ('operator', 'private', ?1, 'epoch-1', 7, 0, ?2)",
            rusqlite::params![agent_id, now.to_rfc3339()],
        )?;
        Ok(())
    })
    .unwrap();
    identity
}

fn seed_stalled_deleted_cleanup_repair(
    host: &RuntimeHost,
    agent_id: &str,
    deletion_id: &str,
    identity: &AgentIdentityRecord,
) -> AgentDeletionJob {
    let mut job = insert_deletion_job(
        host,
        agent_id,
        deletion_id,
        AgentDeletionStatus::NeedsAttention,
        AgentDeletionPhase::Finalize,
        identity.revision,
        1,
    );
    job.mode = AgentDeletionMode::CleanupRepair;
    job.requested_by = "legacy_residue_scanner".into();
    job.created_at = Utc::now();
    job.updated_at = job.created_at;
    job.last_error = Some("private history cleanup proof is missing".into());
    host.runtime_db().agent_deletions().update(&job).unwrap();
    job
}

#[tokio::test]
async fn deleted_cleanup_repair_scopes_projection_snapshot_and_cascades() {
    let (_home, host) = test_host();
    let agent = "sealed";
    let identity = seed_deleted_with_cursor(&host, agent, 4);
    seed_stalled_deleted_cleanup_repair(&host, agent, "del-mixed", &identity);
    {
        let db = host.runtime_db();
        let conn = db.connection().unwrap();
        // Simulate imported historical projections whose briefs are gone.
        // The real preflight and apply both run with enforcement enabled.
        conn.execute_batch(
            "PRAGMA foreign_keys=OFF;
             INSERT INTO operator_inbox_recent VALUES
                ('observer','brief','sealed',NULL,1,'t'),
                ('other','brief','sealed-other',NULL,1,'t');
             INSERT INTO operator_inbox_causes VALUES
                ('observer',1,'cause','brief'),('other',1,'cause','brief');
             PRAGMA foreign_keys=ON;
             INSERT INTO agent_brief_read_cursors
                (principal_id,visibility_scope_id,agent_id,event_log_epoch,
                 read_through_event_seq,revision,updated_at)
                VALUES ('second','private','sealed','old',2,1,'t');
             CREATE TABLE IF NOT EXISTS memory_index_cursors(
                runtime_id TEXT,agent_id TEXT,cursor_kind TEXT,last_change_seq INTEGER,
                updated_at TEXT, PRIMARY KEY(runtime_id,agent_id,cursor_kind));
             INSERT INTO memory_index_cursors VALUES ('import','sealed','memory',11,'t');
             INSERT INTO operator_notifications VALUES
                ('n','sealed','t',json_object('agent_id','sealed','notification_id','n','message','private-text')),
                ('n','sealed-other','t',json_object('agent_id','sealed-other','notification_id','n'));",
        ).unwrap();
    }
    let inspect = host.inspect_deletion_repair(agent).await.unwrap();
    let wire = serde_json::to_value(&inspect.diagnostic).unwrap();
    assert_eq!(wire["next_action"], "finish_deleted_cleanup", "{wire}");
    assert_eq!(
        wire["sealed_id_cleanup"],
        serde_json::json!({
            "read_cursors": 2,
            "index_cursors": 1,
            "notifications": 1,
            "inbox_records": 1,
            "inbox_causes": 1,
            "deletion_quiesce_audits": 0,
            "agent_recreated_audits": 0,
            "irreversible_audit_erasure": false,
            "agent_states": 0,
            "agent_bootstraps": 0,
            "agent_capability_policy_rules": 0,
            "agent_capability_policy_records": 0,
            "agent_message_policy_rules": 0,
            "agent_message_policy_records": 0,
            "agent_durability_records": 0,
            "agent_lifecycle_attachment_records": 0,
            "irreversible_state_and_policy_erasure": false,
        })
    );
    assert!(!wire.to_string().contains("private-text"));
    let stale = repair_request_from(&inspect, true);
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE operator_inbox_causes SET cause_id='replacement' WHERE principal_id='observer'",
            [],
        )
        .unwrap();
    assert!(host
        .apply_deletion_repair(agent, "operator", &stale)
        .await
        .is_err());
    assert_eq!(repair_audit_count(&host, agent), 0);
    let fresh = host.inspect_deletion_repair(agent).await.unwrap();
    let request = repair_request_from(&fresh, true);
    host.apply_deletion_repair(agent, "operator", &request)
        .await
        .unwrap();
    let db = host.runtime_db();
    let conn = db.connection().unwrap();
    let remaining: (String, String, String) = conn
        .query_row(
            "SELECT (SELECT group_concat(agent_id) FROM operator_notifications),
                (SELECT group_concat(agent_id) FROM operator_inbox_recent),
                (SELECT group_concat(principal_id) FROM operator_inbox_causes)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        remaining,
        ("sealed-other".into(), "sealed-other".into(), "other".into())
    );
    let audit: String = conn
        .query_row(
            "SELECT data_json FROM audit_events WHERE kind='agent_deletion_repair'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(audit.contains("sealed_id_cleanup") && audit.contains("del-mixed"));
    assert!(!audit.contains("private-text") && !audit.contains("deleted_cleanup_repair:"));
}

#[tokio::test]
async fn deleted_cleanup_repair_notification_only_rejects_conflict_and_unknown_cascade() {
    let (_home, host) = test_host();
    let identity = seed_deleted_with_cursor(&host, "sealed", 2);
    seed_stalled_deleted_cleanup_repair(&host, "sealed", "del-notify", &identity);
    let run = |sql: &str| {
        host.runtime_db()
            .connection()
            .unwrap()
            .execute_batch(sql)
            .unwrap()
    };
    run("DELETE FROM agent_brief_read_cursors;
         INSERT INTO operator_notifications VALUES
            ('n','sealed','t',json_object('agent_id','other','notification_id','n'))");
    for sql in [
        "SELECT 1",
        "UPDATE operator_notifications SET payload_json=json_object('agent_id','sealed','notification_id','n');
         CREATE TABLE extra_cascade(id TEXT, owner TEXT, FOREIGN KEY(id,owner)
            REFERENCES operator_notifications(notification_id,agent_id) ON DELETE CASCADE)",
        "DROP TABLE extra_cascade; UPDATE agent_identity_reservations SET reservation_state='active'",
    ] {
        run(sql);
        let blocked = host.inspect_deletion_repair("sealed").await.unwrap();
        assert!(!blocked.diagnostic.safe_to_repair);
        assert!(blocked.diagnostic.confirmation_token.is_none());
    }
    run("UPDATE agent_identity_reservations SET reservation_state='retired'");
    let inspect = host.inspect_deletion_repair("sealed").await.unwrap();
    let request = repair_request_from(&inspect, true);
    host.apply_deletion_repair("sealed", "operator", &request)
        .await
        .unwrap();
}

#[tokio::test]
async fn deleted_cleanup_repair_rolls_back_verification_and_audit_errors() {
    for trigger in [
        "CREATE TRIGGER fail_verify AFTER UPDATE OF status ON agent_deletion_jobs
         BEGIN INSERT INTO agent_brief_read_cursors
            (principal_id,visibility_scope_id,agent_id,event_log_epoch,
             read_through_event_seq,revision,updated_at)
            VALUES ('late','private','sealed','epoch',1,1,'t'); END",
        "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_events
         WHEN NEW.kind='agent_deletion_repair' BEGIN SELECT RAISE(ABORT,'audit error'); END",
    ] {
        let (_home, host) = test_host();
        let identity = seed_deleted_with_cursor(&host, "sealed", 1);
        seed_stalled_deleted_cleanup_repair(&host, "sealed", "del-fail", &identity);
        host.runtime_db()
            .connection()
            .unwrap()
            .execute_batch(trigger)
            .unwrap();
        let inspect = host.inspect_deletion_repair("sealed").await.unwrap();
        assert!(inspect.diagnostic.safe_to_repair);
        let request = repair_request_from(&inspect, true);
        assert!(host
            .apply_deletion_repair("sealed", "operator", &request)
            .await
            .is_err());
        assert_eq!(repair_audit_count(&host, "sealed"), 0);
        let after = host.inspect_deletion_repair("sealed").await.unwrap();
        assert_eq!(
            after.diagnostic.confirmation_token,
            request.confirmation_token
        );
        assert!(host
            .create_public_named_agent("sealed", None, None, None)
            .await
            .is_err());
    }
}

#[tokio::test]
async fn deleted_cleanup_repair_apply_completes_job_and_allows_same_name_recreate() {
    let (_home, host) = test_host();
    let agent = "deleted-cleanup-repair-finish";
    let identity = seed_deleted_with_cursor(&host, agent, 1);
    let job = seed_stalled_deleted_cleanup_repair(&host, agent, "del-cleanup-finish", &identity);

    // Read-only preflight offers a scoped token, never safe_to_delete.
    let inspect = host
        .inspect_deletion_repair(agent)
        .await
        .expect("deleted cleanup repair finish must return a diagnostic");
    assert!(inspect.dry_run && !inspect.applied);
    assert!(
        inspect.diagnostic.safe_to_repair,
        "sealed ID should be repairable, blockers={:?}",
        inspect.diagnostic.blockers
    );
    assert!(!inspect.diagnostic.safe_to_delete);
    let token = inspect
        .diagnostic
        .confirmation_token
        .clone()
        .expect("scoped confirmation token");
    assert!(token.starts_with("deleted_cleanup_repair:"));
    assert_eq!(
        inspect.diagnostic.verdict,
        AgentDeletionRepairVerdict::RepairRequired
    );

    let before_audits = repair_audit_count(&host, agent);
    let request = repair_request_from(&inspect, true);
    let applied = host
        .apply_deletion_repair(agent, "operator", &request)
        .await
        .expect("apply must complete the original cleanup_repair job");
    assert!(applied.applied && !applied.dry_run && !applied.idempotent);
    assert!(applied.audit_id.is_some());

    // Original job reached a terminal state; identity stays a Deleted tombstone.
    let completed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent)
        .unwrap()
        .unwrap();
    assert_eq!(completed.deletion_id, job.deletion_id);
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(
        host.agent_identity_record(agent).unwrap().unwrap().status,
        AgentRegistryStatus::Deleted
    );
    // Read cursor cleared; exactly one audit row added.
    let cursors: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agent_brief_read_cursors WHERE agent_id = ?1",
            [agent],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursors, 0);
    assert_eq!(repair_audit_count(&host, agent), before_audits + 1);

    // Idempotent replay returns the completed result without new audit.
    let replay = host
        .apply_deletion_repair(agent, "operator", &request)
        .await
        .expect("replay must be idempotent");
    assert!(replay.applied && replay.idempotent);
    assert_eq!(repair_audit_count(&host, agent), before_audits + 1);

    // Same-name recreation now succeeds after the old generation finished.
    let recreated = host
        .create_public_named_agent(agent, None, None, None)
        .await
        .expect("same-name create must not return deletion_incomplete");
    assert_eq!(recreated.identity.agent_id, agent);
    assert!(host
        .apply_deletion_repair(agent, "operator", &request)
        .await
        .is_err());
    assert_eq!(
        host.agent_identity_record(agent)
            .unwrap()
            .unwrap()
            .incarnation,
        2
    );
}

#[tokio::test]
async fn deleted_cleanup_repair_apply_rejects_changed_evidence() {
    let (_home, host) = test_host();
    let agent = "deleted-cleanup-repair-stale";
    let identity = seed_deleted_with_cursor(&host, agent, 1);
    seed_stalled_deleted_cleanup_repair(&host, agent, "del-cleanup-stale", &identity);

    let inspect = host.inspect_deletion_repair(agent).await.unwrap();
    assert!(inspect.diagnostic.safe_to_repair);
    let request = repair_request_from(&inspect, true);

    // Queue apply behind the same bootstrap lock as recreation. A writer
    // settling before admission must invalidate the dry-run snapshot.
    let lock = host.agent_bootstrap_lock(agent);
    let guard = lock.lock().await;
    let applying = host.apply_deletion_repair(agent, "operator", &request);
    tokio::pin!(applying);
    tokio::select! {
        biased;
        result = &mut applying => panic!("apply bypassed lifecycle lock: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_brief_read_cursors SET read_through_event_seq = 99 WHERE agent_id = ?1",
            [agent],
        )
        .unwrap();

    drop(guard);
    let err = applying
        .await
        .expect_err("changed evidence must be rejected");
    match err {
        PublicAgentError::StaleRepairEvidence { .. }
        | PublicAgentError::DeletionRepairBlocked { .. } => {}
        other => panic!("expected Stale/Blocked, got {other:?}"),
    }
    // Zero business writes: job still NeedsAttention, cursor still present.
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(agent)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::NeedsAttention
    );
}

#[tokio::test]
async fn deleted_cleanup_repair_rejects_cross_action_token() {
    let (_home, host) = test_host();
    let agent = "deleted-cleanup-repair-cross-action";
    let identity = seed_deleted_with_cursor(&host, agent, 1);
    seed_stalled_deleted_cleanup_repair(&host, agent, "del-cleanup-cross", &identity);

    let inspect = host.inspect_deletion_repair(agent).await.unwrap();
    let mut request = repair_request_from(&inspect, true);
    request.confirmation_token = Some(format!(
        "repair:{}:del-cleanup-cross:deadbeefdeadbeef",
        agent
    ));
    let err = host
        .apply_deletion_repair(agent, "operator", &request)
        .await
        .expect_err("a generic repair token must not authorize the deleted finish action");
    match err {
        PublicAgentError::StaleRepairEvidence { .. }
        | PublicAgentError::DeletionRepairBlocked { .. } => {}
        other => panic!("expected Stale/Blocked, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// #6024: a `Deleted` identity whose unique `cleanup_repair` job is stalled at
// `needs_attention / finalize` but still carries historical `completed_at` and
// a stale `required_input` from a pre-#6013 terminalizer. This is the exact
// on-disk shape that was previously rejected `deleted_cleanup_job_mismatch`.
// ---------------------------------------------------------------------------

fn seed_legacy_terminal_metadata(
    host: &RuntimeHost,
    agent_id: &str,
    deletion_id: &str,
    identity: &AgentIdentityRecord,
) -> AgentDeletionJob {
    let mut job = seed_stalled_deleted_cleanup_repair(host, agent_id, deletion_id, identity);
    // Historical metadata: a milestone `completed_at` and a stale required
    // input that predates the cleanup-repair finalize flow. Neither is proof.
    job.completed_at = Some(Utc::now() - chrono::Duration::days(3));
    job.required_input = Some(crate::types::AgentDeletionRequiredInput::ManualIntervention);
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_deletion_jobs
             SET completed_at = ?1, payload_json = ?2
             WHERE deletion_id = ?3 AND agent_id = ?4",
            rusqlite::params![
                job.completed_at.unwrap().to_rfc3339(),
                serde_json::to_string(&job).unwrap(),
                deletion_id,
                agent_id,
            ],
        )
        .unwrap();
    job
}

#[tokio::test]
async fn deleted_cleanup_repair_accepts_legacy_completed_at_and_stale_required_input() {
    let (_home, host) = test_host();
    let agent = "deleted-legacy-metadata";
    let identity = seed_deleted_with_cursor(&host, agent, 1);
    let job = seed_legacy_terminal_metadata(&host, agent, "del-legacy-meta", &identity);
    assert!(job.completed_at.is_some() && job.required_input.is_some());

    // Read-only preflight reports the legacy metadata without treating it as
    // proof, and still offers a scoped token.
    let inspect = host
        .inspect_deletion_repair(agent)
        .await
        .expect("legacy metadata diagnostic");
    assert!(
        inspect.diagnostic.safe_to_repair,
        "blockers={:?}",
        inspect.diagnostic.blockers
    );
    assert!(!inspect.diagnostic.safe_to_delete);
    assert_eq!(
        inspect.diagnostic.next_action,
        AgentDeletionRepairNextAction::FinishDeletedCleanup
    );
    assert_eq!(
        inspect.diagnostic.legacy_job_metadata,
        vec!["completed_at".to_owned(), "required_input".to_owned()]
    );
    let token = inspect
        .diagnostic
        .confirmation_token
        .clone()
        .expect("scoped confirmation token");
    assert!(token.starts_with("deleted_cleanup_repair:"));
    // Old rejection never appears for this shape.
    assert!(!inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "deleted_cleanup_job_mismatch"));
    assert_eq!(repair_audit_count(&host, agent), 0);

    let before_audits = repair_audit_count(&host, agent);
    let request = repair_request_from(&inspect, true);
    let applied = host
        .apply_deletion_repair(agent, "operator", &request)
        .await
        .expect("apply must finish the legacy cleanup_repair job");
    assert!(applied.applied && !applied.dry_run && !applied.idempotent);

    // Original job settles to Completed and a fresh completed_at is written;
    // the stale required_input is gone.
    let completed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent)
        .unwrap()
        .unwrap();
    assert_eq!(completed.deletion_id, job.deletion_id);
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert!(completed
        .completed_at
        .is_some_and(|t| t > job.completed_at.unwrap()));
    assert_eq!(completed.required_input, None);
    assert_eq!(
        host.agent_identity_record(agent).unwrap().unwrap().status,
        AgentRegistryStatus::Deleted
    );
    let cursors: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agent_brief_read_cursors WHERE agent_id = ?1",
            [agent],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursors, 0);
    assert_eq!(repair_audit_count(&host, agent), before_audits + 1);

    // Same-name recreation is unblocked after the legacy job finishes.
    let recreated = host
        .create_public_named_agent(agent, None, None, None)
        .await
        .expect("same-name create must not be blocked after legacy cleanup");
    assert_eq!(recreated.identity.agent_id, agent);
}

#[tokio::test]
async fn deleted_cleanup_repair_legacy_metadata_rejects_drift_and_wrong_token() {
    let (_home, host) = test_host();
    let agent = "deleted-legacy-drift";
    let identity = seed_deleted_with_cursor(&host, agent, 1);
    seed_legacy_terminal_metadata(&host, agent, "del-legacy-drift", &identity);

    let inspect = host.inspect_deletion_repair(agent).await.unwrap();
    assert!(inspect.diagnostic.safe_to_repair);
    let request = repair_request_from(&inspect, true);

    // A token minted from a different evidence snapshot must not authorize
    // the finish action for the legacy row.
    let mut wrong = request.clone();
    wrong.confirmation_token = Some(format!("deleted_cleanup_repair:{}", "0".repeat(64)));
    let err = host
        .apply_deletion_repair(agent, "operator", &wrong)
        .await
        .expect_err("wrong token must be rejected");
    match err {
        PublicAgentError::StaleRepairEvidence { .. }
        | PublicAgentError::DeletionRepairBlocked { .. } => {}
        other => panic!("expected Stale/Blocked, got {other:?}"),
    }
    assert_eq!(repair_audit_count(&host, agent), 0);

    // Changing the legacy `required_input` metadata after inspection changes
    // the snapshot digest and forces a fresh inspect.
    let mut mutated = request.clone();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_deletion_jobs
             SET payload_json = json_set(payload_json, '$.required_input', 'abandon_decision')
             WHERE agent_id = ?1",
            [agent],
        )
        .unwrap();
    mutated.confirmation_token = inspect.diagnostic.confirmation_token.clone();
    let err = host
        .apply_deletion_repair(agent, "operator", &mutated)
        .await
        .expect_err("changed legacy metadata must invalidate the snapshot");
    match err {
        PublicAgentError::StaleRepairEvidence { .. }
        | PublicAgentError::DeletionRepairBlocked { .. } => {}
        other => panic!("expected Stale/Blocked, got {other:?}"),
    }
    // Still NeedsAttention and no business write happened.
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(agent)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::NeedsAttention
    );
    assert_eq!(repair_audit_count(&host, agent), 0);
}

#[tokio::test]
async fn deleted_cleanup_repair_legacy_stale_abandon_decision_still_rejected() {
    let (_home, host) = test_host();
    let agent = "deleted-legacy-abandon";
    let identity = seed_deleted_with_cursor(&host, agent, 1);
    let mut job =
        seed_stalled_deleted_cleanup_repair(&host, agent, "del-legacy-abandon", &identity);
    job.completed_at = Some(Utc::now() - chrono::Duration::days(1));
    job.required_input = Some(crate::types::AgentDeletionRequiredInput::AbandonDecision);
    host.runtime_db().agent_deletions().update(&job).unwrap();

    // A stale `abandon_decision` is an explicit operator ask, not harmless
    // legacy metadata: the sealed cleanup finish must stay blocked.
    let inspect = host.inspect_deletion_repair(agent).await.unwrap();
    assert!(!inspect.diagnostic.safe_to_repair);
    assert!(inspect.diagnostic.confirmation_token.is_none());
    assert!(
        inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "deleted_cleanup_job_mismatch"),
        "blockers={:?}",
        inspect.diagnostic.blockers
    );
}

#[tokio::test]
async fn deletion_repair_index_preflight_blocks_unresolved_ownership_until_cleared() {
    let (_home, host) = test_host();
    let target = host
        .create_public_named_agent("index-repair-preflight", None, None, None)
        .await
        .unwrap()
        .identity;
    host.unload_runtime(&target.agent_id).await;
    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    let now_ts = Utc::now().to_rfc3339();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO work_item_delegations
                     (delegation_id, parent_agent_id, parent_work_item_id,
                      child_agent_id, child_work_item_id, state,
                      created_at, updated_at, payload_json)
                 VALUES ('del-preflight-1', 'foreign-parent', 'wi-p1',
                         ?1, 'wi-c1', 'open', ?2, ?2, '{}')",
                rusqlite::params![&target.agent_id, &now_ts],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(host.execute_deletion_job(job.clone()).await.is_err());
    let parked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&target.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked.phase, AgentDeletionPhase::Index);

    // While the shared ownership blocker exists, dry-run inspect must NOT
    // falsely report safe_to_repair = true.
    let blocked_inspect = host
        .inspect_deletion_repair(&target.agent_id)
        .await
        .unwrap();
    assert!(
        !blocked_inspect.diagnostic.safe_to_repair,
        "Index ownership blocker must prevent false safe_to_repair: {:?}",
        blocked_inspect.diagnostic
    );
    assert!(blocked_inspect.diagnostic.confirmation_token.is_none());
    assert!(blocked_inspect
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "private_history_ownership_unresolved"));

    // Once the foreign delegation is resolved, inspect becomes safe_to_repair
    // and applying + executing converges the original job to Completed.
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "DELETE FROM work_item_delegations WHERE delegation_id = 'del-preflight-1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let clear_inspect = host
        .inspect_deletion_repair(&target.agent_id)
        .await
        .unwrap();
    assert!(
        clear_inspect.diagnostic.safe_to_repair,
        "cleared Index ownership must become repairable: {:?}",
        clear_inspect.diagnostic.blockers
    );
    let req = repair_request_from(&clear_inspect, true);
    let applied = host
        .apply_deletion_repair(&target.agent_id, "operator", &req)
        .await
        .unwrap();
    assert!(applied.applied && !applied.idempotent);
    let resumed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&target.agent_id)
        .unwrap()
        .unwrap();
    host.execute_deletion_job(resumed).await.unwrap();
    let (final_id, final_job) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);
    host.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// #6047: Sealed-ID `finish_deleted_cleanup` purges target-scoped
// `deletion_quiesce` and `agent_recreated` rows across incarnations under
// full set-bound confirmation, same-transaction verification, and sanitized
// host summary retention.
// ---------------------------------------------------------------------------

struct IsomorphicSealedAuditFixture {
    identity: AgentIdentityRecord,
    job: AgentDeletionJob,
}

fn seed_isomorphic_sealed_lifecycle_audit_fixture(
    host: &RuntimeHost,
    agent_id: &str,
    deletion_id: &str,
) -> IsomorphicSealedAuditFixture {
    let now = Utc::now();
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.incarnation = 2;
    identity.revision = 5;
    identity.status = AgentRegistryStatus::Deleted;
    identity.deleted_at = Some(now - chrono::Duration::days(5));
    host.append_agent_identity(&identity).unwrap();

    let mut job = seed_stalled_deleted_cleanup_repair(host, agent_id, deletion_id, &identity);
    job.completed_at = Some(now - chrono::Duration::days(3));
    job.required_input = Some(crate::types::AgentDeletionRequiredInput::RepairReconcile);

    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "DELETE FROM agent_episode_continuity WHERE agent_id = ?1",
                [agent_id],
            )?;
            tx.execute(
                "DELETE FROM episode_continuity_seeds WHERE agent_id = ?1",
                [agent_id],
            )?;
            tx.execute(
                "UPDATE agent_identity_reservations
                 SET reservation_state = 'retired', retired_at = ?2
                 WHERE agent_id = ?1",
                rusqlite::params![agent_id, (now - chrono::Duration::days(5)).to_rfc3339()],
            )?;
            tx.execute(
                "UPDATE agent_deletion_jobs
                 SET completed_at = ?1, payload_json = ?2
                 WHERE deletion_id = ?3 AND agent_id = ?4",
                rusqlite::params![
                    job.completed_at.unwrap().to_rfc3339(),
                    serde_json::to_string(&job)?,
                    deletion_id,
                    agent_id,
                ],
            )?;
            tx.execute(
                "DELETE FROM runtime_metadata WHERE key = ?1",
                [format!("agent_deletion_cleanup:{agent_id}")],
            )?;
            tx.execute(
                "INSERT INTO agent_brief_read_cursors
                   (principal_id, visibility_scope_id, agent_id, event_log_epoch,
                    read_through_event_seq, revision, updated_at)
                 VALUES ('operator', 'private', ?1, 'epoch-inc1', 7, 1, ?2)",
                rusqlite::params![agent_id, "2026-10-22T04:07:00.000Z"],
            )?;
            // Three cross-incarnation target-scoped audit rows matching #6047:
            // two legacy `deletion_quiesce` rows lacking incarnation/deletion_id
            // and one `agent_recreated` boundary row between incarnation 1 and 2.
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES
                   ('event_quiesce_inc1', 1, ?1, 'deletion_quiesce', '2026-10-22T04:07:03.538Z',
                    json_object('agent_id', ?1, 'reason', 'agent_deleted', 'private_note', 'SECRET_QUIESCE_PAYLOAD_1'), NULL),
                   ('event_recreated_inc2', 2, ?1, 'agent_recreated', '2026-10-22T04:07:08.793Z',
                    json_object('agent_id', ?1, 'incarnation', 2, 'previous_deleted_at', '2026-10-22T04:07:04.000Z',
                                'deletion_id', 'agentdel_prev_inc1', 'requested_by', 'SECRET_RECREATED_PAYLOAD'), 2),
                   ('event_quiesce_inc2', 3, ?1, 'deletion_quiesce', '2026-10-24T01:55:34.727Z',
                    json_object('agent_id', ?1, 'reason', 'agent_deleted', 'private_note', 'SECRET_QUIESCE_PAYLOAD_2'), NULL)",
                [agent_id],
            )?;
            // Host-scoped and foreign-agent audit rows that must remain untouched.
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
                 VALUES
                   ('event_host_keep_1', 9001, NULL, 'agent_deletion_admitted', '2026-10-24T01:55:30.000Z',
                    json_object('target_agent_id', ?1, 'note', 'host_audit_referencing_target')),
                   ('event_host_keep_2', 9002, NULL, 'deletion_quiesce', '2026-10-24T01:55:31.000Z',
                    json_object('host_scope', 1)),
                   ('event_other_keep_1', 1, 'other-agent-6047', 'deletion_quiesce', '2026-10-22T04:07:03.538Z',
                    json_object('agent_id', 'other-agent-6047')),
                   ('event_other_keep_2', 2, 'other-agent-6047', 'agent_recreated', '2026-10-22T04:07:08.793Z',
                    json_object('agent_id', 'other-agent-6047', 'incarnation', 2)),
                   ('event_other_keep_3', 3, 'other-agent-6047', 'turn_completed', '2026-10-25T00:00:00.000Z',
                    json_object('agent_id', 'other-agent-6047'))",
                [agent_id],
            )?;
            Ok(())
        })
        .unwrap();

    IsomorphicSealedAuditFixture { identity, job }
}

fn assert_no_purged_audit_secrets(serialized: &str) {
    for forbidden in [
        "SECRET_QUIESCE_PAYLOAD_1",
        "SECRET_RECREATED_PAYLOAD",
        "SECRET_QUIESCE_PAYLOAD_2",
        "event_quiesce_inc1",
        "event_recreated_inc2",
        "event_quiesce_inc2",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "leaked forbidden audit token `{forbidden}` in: {serialized}"
        );
    }
}

#[tokio::test]
async fn deleted_cleanup_repair_purges_cross_incarnation_lifecycle_audits_and_allows_recreate() {
    let (_home, host) = test_host();
    let agent = "sealed-ops-6047";
    let fx = seed_isomorphic_sealed_lifecycle_audit_fixture(&host, agent, "agentdel_6047_iso");
    assert_eq!(fx.identity.incarnation, 2);
    assert_eq!(fx.identity.revision, 5);

    let total_audits_before: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM audit_events", [], |r| r.get(0))
        .unwrap();

    // 1. Read-only GET inspect preview and POST(apply=false) preview perform zero writes,
    //    explain both audit counts and irreversibility, and leak zero raw audit bodies.
    let inspect = host
        .inspect_deletion_repair(agent)
        .await
        .expect("isomorphic #6047 fixture must produce diagnostic");
    assert!(inspect.dry_run && !inspect.applied && inspect.audit_id.is_none());
    assert!(
        inspect.diagnostic.safe_to_repair,
        "blockers={:?}",
        inspect.diagnostic.blockers
    );
    assert!(!inspect.diagnostic.safe_to_delete);
    assert_eq!(
        inspect.diagnostic.next_action,
        AgentDeletionRepairNextAction::FinishDeletedCleanup
    );
    assert_eq!(
        inspect.diagnostic.legacy_job_metadata,
        vec!["completed_at".to_owned(), "required_input".to_owned()]
    );
    let sealed_counts = inspect
        .diagnostic
        .sealed_id_cleanup
        .as_ref()
        .expect("sealed_id_cleanup counts");
    assert_eq!(sealed_counts.read_cursors, 1);
    assert_eq!(sealed_counts.deletion_quiesce_audits, 2);
    assert_eq!(sealed_counts.agent_recreated_audits, 1);
    assert!(sealed_counts.irreversible_audit_erasure);
    let notice = sealed_counts
        .audit_erasure_notice
        .as_deref()
        .expect("irreversibility notice must be present when lifecycle audits will be deleted");
    assert!(notice.contains("permanently deleted") && notice.contains("cannot be recovered"));

    let inspect_json = serde_json::to_string(&inspect).unwrap();
    assert_no_purged_audit_secrets(&inspect_json);

    let dry_post_req = repair_request_from(&inspect, false);
    let dry_post = host
        .apply_deletion_repair(agent, "operator", &dry_post_req)
        .await
        .expect("dry-run POST must succeed without writes");
    assert!(dry_post.dry_run && !dry_post.applied && dry_post.audit_id.is_none());
    assert_no_purged_audit_secrets(&serde_json::to_string(&dry_post).unwrap());

    let (total_audits_after_preview, target_audits_after_preview, proof_after_preview): (
        i64,
        i64,
        i64,
    ) = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM audit_events),
                (SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1),
                (SELECT COUNT(*) FROM runtime_metadata WHERE key = ?2)",
            rusqlite::params![agent, format!("agent_deletion_cleanup:{agent}")],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(total_audits_after_preview, total_audits_before);
    assert_eq!(target_audits_after_preview, 3);
    assert_eq!(proof_after_preview, 0);

    // 2. Apply without explicit confirmation token or with wrong token must fail closed.
    let mut missing_tok = repair_request_from(&inspect, true);
    missing_tok.confirmation_token = None;
    assert!(host
        .apply_deletion_repair(agent, "operator", &missing_tok)
        .await
        .is_err());
    let mut wrong_tok = repair_request_from(&inspect, true);
    wrong_tok.confirmation_token = Some(format!("deleted_cleanup_repair:{}", "f".repeat(64)));
    assert!(host
        .apply_deletion_repair(agent, "operator", &wrong_tok)
        .await
        .is_err());
    let still_three: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
            [agent],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(still_three, 3);

    // 3. Confirmed apply purges target's two lifecycle audit kinds and cursor,
    //    verifies empty private store, writes CleanupProof, completes original job,
    //    and records only a sanitized host-scoped summary.
    let apply_req = repair_request_from(&inspect, true);
    let applied = host
        .apply_deletion_repair(agent, "operator", &apply_req)
        .await
        .expect("confirmed apply must finish sealed cleanup");
    assert!(applied.applied && !applied.dry_run && !applied.idempotent);
    let applied_audit_id = applied.audit_id.clone().expect("host summary audit_id");
    assert_no_purged_audit_secrets(&serde_json::to_string(&applied).unwrap());

    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        agent,
    )
    .expect("full unmodified private-history clearance check must pass");

    let conn = host.runtime_db().connection().unwrap();
    let (target_audits, target_cursors, proof_raw): (i64, i64, String) = conn
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1),
                (SELECT COUNT(*) FROM agent_brief_read_cursors WHERE agent_id = ?1),
                (SELECT value FROM runtime_metadata WHERE key = ?2)",
            rusqlite::params![agent, format!("agent_deletion_cleanup:{agent}")],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(target_audits, 0);
    assert_eq!(target_cursors, 0);
    let proof_val: serde_json::Value = serde_json::from_str(&proof_raw).unwrap();
    assert_eq!(
        proof_val,
        serde_json::json!({
            "incarnation": 2,
            "settled": true,
            "purged": true,
        })
    );

    // Pre-existing host audits and other-agent audits remain verbatim.
    let preserved_ids: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT audit_event_id FROM audit_events
                 WHERE audit_event_id IN (
                    'event_host_keep_1', 'event_host_keep_2',
                    'event_other_keep_1', 'event_other_keep_2', 'event_other_keep_3'
                 )
                 ORDER BY audit_event_id",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(
        preserved_ids,
        vec![
            "event_host_keep_1",
            "event_host_keep_2",
            "event_other_keep_1",
            "event_other_keep_2",
            "event_other_keep_3",
        ]
    );

    // Host summary audit (`agent_id IS NULL`) captures counts, digest, and result without secrets or token.
    let (summary_agent_id, summary_json): (Option<String>, String) = conn
        .query_row(
            "SELECT agent_id, data_json FROM audit_events WHERE audit_event_id = ?1",
            [&applied_audit_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(summary_agent_id.is_none(), "summary must be host-scoped");
    assert_no_purged_audit_secrets(&summary_json);
    assert!(!summary_json.contains("deleted_cleanup_repair:"));
    let summary_val: serde_json::Value = serde_json::from_str(&summary_json).unwrap();
    let audit_body = summary_val.get("data").unwrap_or(&summary_val);
    assert_eq!(
        audit_body["scope"],
        "finish_deleted_cleanup:agentdel_6047_iso"
    );
    assert_eq!(audit_body["result"], "applied");
    assert_eq!(
        audit_body["evidence_hash"],
        inspect.diagnostic.evidence_hash
    );
    assert_eq!(
        audit_body["repair_response"]["diagnostic"]["sealed_id_cleanup"]["deletion_quiesce_audits"],
        2
    );
    assert_eq!(
        audit_body["repair_response"]["diagnostic"]["sealed_id_cleanup"]["agent_recreated_audits"],
        1
    );

    // Identity stays Deleted (no automatic recreation); original job is Completed.
    let post_identity = host.agent_identity_record(agent).unwrap().unwrap();
    assert_eq!(post_identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(post_identity.incarnation, 2);
    let completed_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent)
        .unwrap()
        .unwrap();
    assert_eq!(completed_job.deletion_id, fx.job.deletion_id);
    assert_eq!(completed_job.status, AgentDeletionStatus::Completed);
    assert_eq!(completed_job.required_input, None);
    assert!(completed_job
        .completed_at
        .is_some_and(|ts| ts > fx.job.completed_at.unwrap()));

    // 4. Idempotent retry returns the completed response without adding another audit row.
    let repair_audits_before_replay = repair_audit_count(&host, agent);
    let replay = host
        .apply_deletion_repair(agent, "operator", &apply_req)
        .await
        .expect("identical replay must be idempotent");
    assert!(replay.applied && replay.idempotent);
    assert_eq!(replay.audit_id.as_deref(), Some(applied_audit_id.as_str()));
    assert_eq!(
        repair_audit_count(&host, agent),
        repair_audits_before_replay
    );

    // 5. Subsequent independent same-name create succeeds at incarnation 3,
    //    and old confirmation tokens cannot act on the new incarnation.
    let recreated = host
        .create_public_named_agent(agent, None, None, None)
        .await
        .expect("same-name create must succeed once sealed cleanup completes");
    assert_eq!(recreated.identity.agent_id, agent);
    assert_eq!(recreated.identity.incarnation, 3);
    assert_eq!(recreated.identity.status, AgentRegistryStatus::Active);

    assert!(
        host.apply_deletion_repair(agent, "operator", &apply_req)
            .await
            .is_err(),
        "stale token from incarnation 2 must not apply after reincarnation"
    );
    let mut forged_inc3 = apply_req.clone();
    forged_inc3.expected_incarnation = 3;
    assert!(
        host.apply_deletion_repair(agent, "operator", &forged_inc3)
            .await
            .is_err(),
        "old token with bumped incarnation must be rejected on active incarnation 3"
    );
    let new_inc_recreated_audits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1 AND kind = 'agent_recreated'",
            [agent],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        new_inc_recreated_audits, 1,
        "new incarnation's own agent_recreated boundary must survive rejected stale requests"
    );
    drop(conn);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleted_cleanup_repair_rejects_disallowed_history_revival_mismatch_and_conflicts() {
    // 1. Disallowed target-scoped audit kind (even alongside valid deletion_quiesce/agent_recreated)
    {
        let (_home, host) = test_host();
        let agent = "sealed-disallowed-audit";
        seed_isomorphic_sealed_lifecycle_audit_fixture(&host, agent, "del-disallowed-audit");
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
                 VALUES ('event_disallowed_turn', 4, ?1, 'turn_completed', '2026-10-24T02:00:00Z',
                         json_object('secret', 'DISALLOWED_TURN_BODY'))",
                [agent],
            )
            .unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(!inspect.diagnostic.safe_to_repair);
        assert!(inspect.diagnostic.confirmation_token.is_none());
        assert!(
            inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == "private_history_residue:audit_events"),
            "blockers={:?}",
            inspect.diagnostic.blockers
        );
        let serialized = serde_json::to_string(&inspect).unwrap();
        assert!(!serialized.contains("DISALLOWED_TURN_BODY"));
        assert_no_purged_audit_secrets(&serialized);

        let mut forced = repair_request_from(&inspect, true);
        forced.confirmation_token = Some(format!("deleted_cleanup_repair:{}", "a".repeat(64)));
        assert!(host
            .apply_deletion_repair(agent, "operator", &forced)
            .await
            .is_err());
        let remaining_target_audits: i64 = host
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
                [agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining_target_audits, 4, "zero partial cleanup allowed");
    }

    // 2. Disallowed private table residue (`messages`) alongside valid lifecycle audits
    {
        let (_home, host) = test_host();
        let agent = "sealed-disallowed-messages";
        seed_isomorphic_sealed_lifecycle_audit_fixture(&host, agent, "del-disallowed-msg");
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO messages
                   (evidence_id, agent_id, created_at, kind, preview, payload_json)
                 VALUES ('msg-1', ?1, '2026-10-24T01:00:00Z', 'user_input',
                         'SECRET_USER_MSG', json_object('agent_id', ?1))",
                [agent],
            )
            .unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(!inspect.diagnostic.safe_to_repair);
        assert!(inspect.diagnostic.confirmation_token.is_none());
        assert!(
            inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == "private_history_residue:messages"),
            "blockers={:?}",
            inspect.diagnostic.blockers
        );
        assert!(!serde_json::to_string(&inspect)
            .unwrap()
            .contains("SECRET_USER_MSG"));
    }

    // 3. Post-preview injection of disallowed audit row AND post-preview target revival
    for post_preview_mutation in ["inject_disallowed_audit", "revive_identity"] {
        let (_home, host) = test_host();
        let agent = "sealed-post-preview-block";
        seed_isomorphic_sealed_lifecycle_audit_fixture(&host, agent, "del-post-preview");
        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(inspect.diagnostic.safe_to_repair);
        let req = repair_request_from(&inspect, true);

        let conn = host.runtime_db().connection().unwrap();
        if post_preview_mutation == "inject_disallowed_audit" {
            conn.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
                 VALUES ('event_late_disallowed', 99, ?1, 'tool_called', '2026-10-25T00:00:00Z', '{}')",
                [agent],
            )
            .unwrap();
        } else {
            conn.execute(
                "UPDATE agent_identities
                 SET status = 'active',
                     payload_json = json_set(json_remove(payload_json, '$.deleted_at'), '$.status', 'active')
                 WHERE agent_id = ?1",
                [agent],
            )
            .unwrap();
            conn.execute(
                "UPDATE agent_identity_reservations
                 SET reservation_state = 'active', retired_at = NULL
                 WHERE agent_id = ?1",
                [agent],
            )
            .unwrap();
        }

        assert!(
            host.apply_deletion_repair(agent, "operator", &req)
                .await
                .is_err(),
            "mutation `{post_preview_mutation}` after preview must abort apply"
        );
        let quiesce_still_there: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1 AND kind IN ('deletion_quiesce', 'agent_recreated')",
                [agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            quiesce_still_there, 3,
            "zero partial deletion on `{post_preview_mutation}`"
        );
    }

    // 4. Job mismatch, live resource, ownership conflict, and DELETE trigger on audit_events
    for (case_label, setup_sql, expected_blocker) in [
        (
            "job_revision_mismatch",
            "UPDATE agent_deletion_jobs
             SET payload_json = json_set(payload_json, '$.expected_identity_revision', 999)
             WHERE agent_id = 'sealed-gate-matrix'",
            "deleted_cleanup_job_mismatch",
        ),
        (
            "open_supervision_resource",
            "INSERT INTO agent_supervisions
               (supervision_id, supervisor_agent_id, child_agent_id, state,
                revision, created_at, updated_at, payload_json)
             VALUES ('sup-open', 'parent-x', 'sealed-gate-matrix', 'active',
                     1, '2026-10-22T00:00:00Z', '2026-10-22T00:00:00Z', '{}')",
            "deleted_cleanup_unsettled",
        ),
        (
            "live_timer_resource",
            "INSERT INTO timers
               (timer_id, agent_id, status, created_at, duration_ms, next_fire_at,
                updated_at, payload_json)
             VALUES ('tmr-live', 'sealed-gate-matrix', 'active',
                     '2026-10-22T00:00:00Z', 60000, '2026-12-30T00:00:00Z',
                     '2026-10-22T00:00:00Z', json_object('agent_id', 'sealed-gate-matrix'))",
            "private_history_not_cleared",
        ),
        (
            "notification_ownership_conflict",
            "INSERT INTO operator_notifications VALUES
               ('notif-bad', 'sealed-gate-matrix', '2026-10-22T00:00:00Z',
                json_object('agent_id', 'other-owner', 'notification_id', 'notif-bad'))",
            "deleted_cleanup_ownership_conflict",
        ),
        (
            "unexpected_audit_delete_trigger",
            "CREATE TRIGGER unexpected_audit_delete AFTER DELETE ON audit_events
             BEGIN SELECT 1; END",
            "deleted_cleanup_unknown_cascade",
        ),
    ] {
        let (_home, host) = test_host();
        seed_history_limbo_identity(&host, "parent-x", 1);
        let agent = "sealed-gate-matrix";
        seed_isomorphic_sealed_lifecycle_audit_fixture(&host, agent, "del-gate-matrix");
        host.runtime_db()
            .connection()
            .unwrap()
            .execute_batch(setup_sql)
            .unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(
            !inspect.diagnostic.safe_to_repair,
            "case `{case_label}` must block safe_to_repair"
        );
        assert!(inspect.diagnostic.confirmation_token.is_none());
        assert!(
            inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == expected_blocker),
            "case `{case_label}` expected `{expected_blocker}`, got {:?}",
            inspect.diagnostic.blockers
        );
    }
}

#[tokio::test]
async fn deleted_cleanup_repair_rejects_same_count_audit_row_swap_and_rolls_back_mid_tx_failure() {
    // Part A: Same-count row replacement after preview ("预览后同数换行") must invalidate token
    // with zero partial cleanup.
    {
        let (_home, host) = test_host();
        let agent = "sealed-same-count-swap";
        seed_isomorphic_sealed_lifecycle_audit_fixture(&host, agent, "del-same-count-swap");

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(inspect.diagnostic.safe_to_repair);
        assert_eq!(
            inspect
                .diagnostic
                .sealed_id_cleanup
                .as_ref()
                .unwrap()
                .deletion_quiesce_audits,
            2
        );
        let stale_req = repair_request_from(&inspect, true);

        // Replace one `deletion_quiesce` row with a different `deletion_quiesce` row,
        // keeping `deletion_quiesce_audits == 2` and `agent_recreated_audits == 1`.
        host.runtime_db()
            .connection()
            .unwrap()
            .execute_batch(
                "DELETE FROM audit_events WHERE audit_event_id = 'event_quiesce_inc2';
                 INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
                 VALUES
                   ('event_quiesce_swapped', 4, 'sealed-same-count-swap', 'deletion_quiesce',
                    '2026-10-24T01:55:34.727Z', '{\"swapped\":true}');",
            )
            .unwrap();

        let err = host
            .apply_deletion_repair(agent, "operator", &stale_req)
            .await
            .expect_err("same-count audit row replacement must be rejected");
        assert!(
            matches!(err, PublicAgentError::StaleRepairEvidence { .. }),
            "expected StaleRepairEvidence, got {err:?}"
        );

        let (remaining_target, remaining_cursors): (i64, i64) = host
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1),
                    (SELECT COUNT(*) FROM agent_brief_read_cursors WHERE agent_id = ?1)",
                [agent],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(remaining_target, 3);
        assert_eq!(remaining_cursors, 1);
        assert_eq!(repair_audit_count(&host, agent), 0);

        // Even deleting and re-inserting identical columns at a new SQLite rowid
        // invalidates the preview token.
        let fresh = host.inspect_deletion_repair(agent).await.unwrap();
        let stale_rowid_req = repair_request_from(&fresh, true);
        host.runtime_db()
            .connection()
            .unwrap()
            .execute_batch(
                "DELETE FROM audit_events WHERE audit_event_id = 'event_recreated_inc2';
                 INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES
                   ('event_recreated_inc2', 2, 'sealed-same-count-swap', 'agent_recreated',
                    '2026-10-22T04:07:08.793Z',
                    json_object('agent_id', 'sealed-same-count-swap', 'incarnation', 2,
                                'previous_deleted_at', '2026-10-22T04:07:04.000Z',
                                'deletion_id', 'agentdel_prev_inc1',
                                'requested_by', 'SECRET_RECREATED_PAYLOAD'), 2);",
            )
            .unwrap();
        assert!(host
            .apply_deletion_repair(agent, "operator", &stale_rowid_req)
            .await
            .is_err());
        let still_three: i64 = host
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
                [agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_three, 3);
    }

    // Part B: Mid-transaction failure AFTER lifecycle audits & projections were deleted
    // rolls back all deleted audit rows, projections, proof, job state, and host summary.
    for trigger in [
        "CREATE TRIGGER fail_after_job_finalize AFTER UPDATE OF status ON agent_deletion_jobs
         BEGIN INSERT INTO agent_brief_read_cursors
            (principal_id, visibility_scope_id, agent_id, event_log_epoch,
             read_through_event_seq, revision, updated_at)
            VALUES ('rogue', 'private', 'sealed-rollback-6047', 'epoch', 1, 1, 't'); END",
        "CREATE TRIGGER fail_host_summary_write BEFORE INSERT ON audit_events
         WHEN NEW.kind = 'agent_deletion_repair'
         BEGIN SELECT RAISE(ABORT, 'simulated host audit failure'); END",
    ] {
        let (_home, host) = test_host();
        let agent = "sealed-rollback-6047";
        seed_isomorphic_sealed_lifecycle_audit_fixture(&host, agent, "del-rollback-6047");
        host.runtime_db()
            .connection()
            .unwrap()
            .execute_batch(trigger)
            .unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(inspect.diagnostic.safe_to_repair);
        let req = repair_request_from(&inspect, true);
        assert!(host
            .apply_deletion_repair(agent, "operator", &req)
            .await
            .is_err());

        let conn = host.runtime_db().connection().unwrap();
        let (restored_audits, restored_cursors, proof_count): (i64, i64, i64) = conn
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1),
                    (SELECT COUNT(*) FROM agent_brief_read_cursors WHERE agent_id = ?1),
                    (SELECT COUNT(*) FROM runtime_metadata WHERE key = ?2)",
                rusqlite::params![agent, format!("agent_deletion_cleanup:{agent}")],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            restored_audits, 3,
            "all 3 target lifecycle audits must roll back intact"
        );
        assert_eq!(restored_cursors, 1, "read cursor must roll back intact");
        assert_eq!(proof_count, 0, "cleanup proof must roll back");
        assert_eq!(repair_audit_count(&host, agent), 0);
        assert_eq!(
            host.runtime_db()
                .agent_deletions()
                .latest_for_agent(agent)
                .unwrap()
                .unwrap()
                .status,
            AgentDeletionStatus::NeedsAttention
        );
    }
}

// ---------------------------------------------------------------------------
// #6083: Sealed-ID `finish_deleted_cleanup` clears the 8 passive canonical
// state/policy tables across incarnations under full row-set confirmation,
// passive `agent_states` validation, fast-fail indexed non-sealed table
// enumeration, and late `agent_states` write fencing.
// ---------------------------------------------------------------------------

fn seed_isomorphic_6083_server_ops_fixture(
    host: &RuntimeHost,
    agent_id: &str,
    deletion_id: &str,
) -> IsomorphicSealedAuditFixture {
    let fx = seed_isomorphic_sealed_lifecycle_audit_fixture(host, agent_id, deletion_id);
    let data_dir = host.config().data_dir.clone();
    let mut passive_state = crate::types::AgentState::new(agent_id);
    passive_state.status = crate::types::AgentStatus::Stopped;
    passive_state.attached_workspaces = vec![crate::types::agent_home_workspace_id(agent_id)];
    passive_state.active_workspace_entry = Some(
        crate::runtime::workspace::canonical_agent_home_active_entry(
            &data_dir,
            agent_id,
            crate::system::WorkspaceAccessMode::ExclusiveWrite,
        )
        .unwrap(),
    );
    let active_ws_id = passive_state
        .active_workspace_entry
        .as_ref()
        .unwrap()
        .workspace_id
        .clone();
    let state_json = serde_json::to_string(&passive_state).unwrap();
    let bootstrap = AgentBootstrapRecord::legacy_ready(agent_id);
    let bootstrap_json = serde_json::to_string(&bootstrap).unwrap();

    host.runtime_db()
        .transaction(|tx| {
            // 1 passive stopped agent_states row (timestamp after deleted_at, matching #6083).
            tx.execute(
                "INSERT INTO agent_states
                   (agent_id, status, turn_index, current_run_id, current_work_item_id,
                    active_workspace_id, updated_at, payload_json, control_revision)
                 VALUES (?1, 'stopped', 0, NULL, NULL, ?2, '2026-11-06T00:18:27.545Z', ?3, 1)",
                rusqlite::params![agent_id, active_ws_id, state_json],
            )?;
            // 1 agent_bootstraps row.
            tx.execute(
                "INSERT INTO agent_bootstraps
                   (agent_id, status, revision, created_at, updated_at, payload_json)
                 VALUES (?1, 'ready', 0, '2026-10-22T04:00:00.000Z', '2026-10-22T04:00:00.000Z', ?2)",
                rusqlite::params![agent_id, bootstrap_json],
            )?;
            // 2 capability policy records (rev 0 & 3) + 12 rules (6 per revision).
            let cap_families = [
                crate::types::AgentCapabilityFamily::CoreAgent,
                crate::types::AgentCapabilityFamily::LocalEnvironment,
                crate::types::AgentCapabilityFamily::Web,
                crate::types::AgentCapabilityFamily::AgentCreation,
                crate::types::AgentCapabilityFamily::AuthorityExpanding,
                crate::types::AgentCapabilityFamily::ExternalTrigger,
            ];
            let created_at = chrono::DateTime::parse_from_rfc3339("2026-10-22T04:00:00.000Z")
                .unwrap()
                .with_timezone(&Utc);
            for rev in [0_u64, 3_u64] {
                let cap_rules: Vec<crate::types::AgentCapabilityPolicyRule> = cap_families
                    .iter()
                    .map(|&family| crate::types::AgentCapabilityPolicyRule {
                        family,
                        effect: crate::types::AgentPolicyEffect::Allow,
                    })
                    .collect();
                let cap_record = crate::types::AgentCapabilityPolicyRecord {
                    agent_id: agent_id.to_owned(),
                    revision: rev,
                    rules: cap_rules,
                    created_at,
                };
                tx.execute(
                    "INSERT INTO agent_capability_policy_records
                       (agent_id, revision, created_at, payload_json)
                     VALUES (?1, ?2, '2026-10-22T04:00:00.000Z', ?3)",
                    rusqlite::params![
                        agent_id,
                        rev as i64,
                        serde_json::to_string(&cap_record)?
                    ],
                )?;
                for (idx, family_str) in [
                    "core_agent",
                    "local_environment",
                    "web",
                    "agent_creation",
                    "authority_expanding",
                    "external_trigger",
                ]
                .into_iter()
                .enumerate()
                {
                    tx.execute(
                        "INSERT INTO agent_capability_policy_rules
                           (agent_id, revision, rule_index, capability_family, effect)
                         VALUES (?1, ?2, ?3, ?4, 'allow')",
                        rusqlite::params![agent_id, rev as i64, idx as i64, family_str],
                    )?;
                }
                // 2 message policy records (rev 0 & 3) + 4 rules (2 per revision).
                let msg_rules = vec![
                    crate::types::AgentMessagePolicyRule {
                        principal_kind: crate::types::AgentMessagePrincipalKind::Operator,
                        principal_id: Some("SECRET_PRINCIPAL_6083".into()),
                        route: Some("prompt".into()),
                        effect: crate::types::AgentPolicyEffect::Allow,
                    },
                    crate::types::AgentMessagePolicyRule {
                        principal_kind: crate::types::AgentMessagePrincipalKind::PeerAgent,
                        principal_id: Some("SECRET_PEER_6083".into()),
                        route: Some("agent_invocation".into()),
                        effect: crate::types::AgentPolicyEffect::Allow,
                    },
                ];
                let msg_record = crate::types::AgentMessagePolicyRecord {
                    agent_id: agent_id.to_owned(),
                    revision: rev,
                    default_effect: crate::types::AgentPolicyEffect::Deny,
                    rules: msg_rules,
                    created_at,
                };
                tx.execute(
                    "INSERT INTO agent_message_policy_records
                       (agent_id, revision, default_effect, created_at, payload_json)
                     VALUES (?1, ?2, 'deny', '2026-10-22T04:00:00.000Z', ?3)",
                    rusqlite::params![
                        agent_id,
                        rev as i64,
                        serde_json::to_string(&msg_record)?
                    ],
                )?;
                for (idx, (p_kind, p_id, route)) in [
                    ("operator", "SECRET_PRINCIPAL_6083", "prompt"),
                    ("peer_agent", "SECRET_PEER_6083", "agent_invocation"),
                ]
                .into_iter()
                .enumerate()
                {
                    tx.execute(
                        "INSERT INTO agent_message_policy_rules
                           (agent_id, revision, rule_index, principal_kind, principal_id, route, effect)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'allow')",
                        rusqlite::params![agent_id, rev as i64, idx as i64, p_kind, p_id, route],
                    )?;
                }
                // 2 durability records (rev 0 & 3).
                let dur_record = crate::types::AgentDurabilityRecord {
                    agent_id: agent_id.to_owned(),
                    durability: crate::types::AgentCanonicalDurability::Persistent,
                    revision: rev,
                    created_at,
                };
                tx.execute(
                    "INSERT INTO agent_durability_records
                       (agent_id, revision, durability, created_at, payload_json)
                     VALUES (?1, ?2, 'persistent', '2026-10-22T04:00:00.000Z', ?3)",
                    rusqlite::params![
                        agent_id,
                        rev as i64,
                        serde_json::to_string(&dur_record)?
                    ],
                )?;
                // 2 lifecycle attachment records (rev 0 & 3).
                let att_record = crate::types::AgentLifecycleAttachmentRecord {
                    agent_id: agent_id.to_owned(),
                    attachment: crate::types::AgentLifecycleAttachment::Independent,
                    revision: rev,
                    created_at,
                };
                tx.execute(
                    "INSERT INTO agent_lifecycle_attachment_records
                       (agent_id, revision, attachment, created_at, payload_json)
                     VALUES (?1, ?2, 'independent', '2026-10-22T04:00:00.000Z', ?3)",
                    rusqlite::params![
                        agent_id,
                        rev as i64,
                        serde_json::to_string(&att_record)?
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
    fx
}

#[tokio::test]
async fn deleted_cleanup_repair_purges_passive_state_and_policy_tables_and_allows_recreate() {
    let (_home, host) = test_host();
    let agent = "server-ops";
    let other = "other-agent-6083";
    seed_isomorphic_6083_server_ops_fixture(&host, agent, "agentdel_085543b698c9c7d");

    // Seed an active peer with its own state/bootstrap/policy rows that must stay intact.
    let other_identity = AgentIdentityRecord::new(
        other,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.runtime_db()
        .agent_identities()
        .create_with_relations(
            &other_identity,
            &crate::runtime_db::agent_relations::independent_creation_records(
                &other_identity,
                None,
                crate::types::AgentCanonicalDurability::Persistent,
            ),
        )
        .unwrap();
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&crate::types::AgentState::new(other))
        .unwrap();
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(other))
        .unwrap();

    let inspect = host
        .inspect_deletion_repair(agent)
        .await
        .expect("#6083 server-ops fixture must produce diagnostic");
    assert!(inspect.dry_run && !inspect.applied && inspect.audit_id.is_none());
    assert!(
        inspect.diagnostic.safe_to_repair,
        "blockers={:?}",
        inspect.diagnostic.blockers
    );
    assert!(!inspect.diagnostic.safe_to_delete);
    assert_eq!(
        inspect.diagnostic.next_action,
        AgentDeletionRepairNextAction::FinishDeletedCleanup
    );
    let counts = inspect
        .diagnostic
        .sealed_id_cleanup
        .as_ref()
        .expect("sealed_id_cleanup");
    assert_eq!(counts.read_cursors, 1);
    assert_eq!(counts.deletion_quiesce_audits, 2);
    assert_eq!(counts.agent_recreated_audits, 1);
    assert_eq!(counts.agent_states, 1);
    assert_eq!(counts.agent_bootstraps, 1);
    assert_eq!(counts.agent_capability_policy_rules, 12);
    assert_eq!(counts.agent_capability_policy_records, 2);
    assert_eq!(counts.agent_message_policy_rules, 4);
    assert_eq!(counts.agent_message_policy_records, 2);
    assert_eq!(counts.agent_durability_records, 2);
    assert_eq!(counts.agent_lifecycle_attachment_records, 2);
    assert!(counts.irreversible_audit_erasure);
    assert!(counts.irreversible_state_and_policy_erasure);
    assert!(counts
        .state_and_policy_erasure_notice
        .as_deref()
        .is_some_and(|s| s.contains("permanently deleted") && s.contains("cannot be recovered")));

    let preview_serialized = serde_json::to_string(&inspect).unwrap();
    for secret in ["SECRET_PRINCIPAL_6083", "SECRET_PEER_6083"] {
        assert!(
            !preview_serialized.contains(secret),
            "preview leaked {secret}"
        );
    }

    let req = repair_request_from(&inspect, true);
    let applied = host
        .apply_deletion_repair(agent, "operator", &req)
        .await
        .expect("confirmed #6083 apply must succeed");
    assert!(applied.applied && !applied.dry_run && !applied.idempotent);
    let applied_serialized = serde_json::to_string(&applied).unwrap();
    for secret in ["SECRET_PRINCIPAL_6083", "SECRET_PEER_6083"] {
        assert!(
            !applied_serialized.contains(secret),
            "apply response leaked {secret}"
        );
    }

    // All 8 state/policy tables + cursors + target audits are strictly 0 rows;
    // peer rows and host audits remain untouched; only 1 sanitized host summary added.
    let conn = host.runtime_db().connection().unwrap();
    for table in [
        "agent_states",
        "agent_bootstraps",
        "agent_capability_policy_rules",
        "agent_capability_policy_records",
        "agent_message_policy_rules",
        "agent_message_policy_records",
        "agent_durability_records",
        "agent_lifecycle_attachment_records",
        "agent_brief_read_cursors",
        "audit_events",
    ] {
        let remaining: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE agent_id = ?1"),
                [agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0, "{table} must be 0 rows after apply");
    }
    assert!(host
        .runtime_db()
        .agent_states()
        .latest(other)
        .unwrap()
        .is_some());
    let other_bootstraps: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM agent_bootstraps WHERE agent_id = ?1",
            [other],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(other_bootstraps, 1);
    assert_eq!(repair_audit_count(&host, agent), 1);

    let completed_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent)
        .unwrap()
        .unwrap();
    assert_eq!(completed_job.status, AgentDeletionStatus::Completed);
    assert_eq!(
        host.agent_identity_record(agent).unwrap().unwrap().status,
        AgentRegistryStatus::Deleted
    );

    // Idempotent replay adds zero extra audit rows.
    let replay = host
        .apply_deletion_repair(agent, "operator", &req)
        .await
        .expect("idempotent replay must succeed");
    assert!(replay.applied && replay.idempotent);
    assert_eq!(repair_audit_count(&host, agent), 1);

    // Same-name `create` now succeeds as incarnation 3!
    let recreated = host
        .create_public_named_agent(agent, None, None, None)
        .await
        .expect("same-name create after #6083 finish_deleted_cleanup must succeed");
    assert_eq!(recreated.identity.incarnation, 3);
    assert_eq!(recreated.identity.status, AgentRegistryStatus::Active);
}

#[tokio::test]
async fn deleted_cleanup_repair_rejects_active_state_row_swap_and_mixed_history_with_zero_partial_writes(
) {
    // 1. Conflicting/non-passive `agent_states` (even when status column says 'stopped')
    //    must reject without issuing a confirmation token or deleting any rows.
    for (case, mutate_sql) in [
        (
            "column_stopped_payload_running",
            "UPDATE agent_states SET payload_json = json_set(payload_json, '$.status', 'awake_running') WHERE agent_id = 'active-state-6083'",
        ),
        (
            "active_run_id",
            "UPDATE agent_states SET payload_json = json_set(payload_json, '$.current_run_id', 'run-live') WHERE agent_id = 'active-state-6083'",
        ),
        (
            "sleeping_until",
            "UPDATE agent_states SET payload_json = json_set(payload_json, '$.sleeping_until', '2099-01-01T00:00:00Z') WHERE agent_id = 'active-state-6083'",
        ),
        (
            "corrupt_payload",
            "UPDATE agent_states SET payload_json = '{not-valid-json' WHERE agent_id = 'active-state-6083'",
        ),
    ] {
        let (_home, host) = test_host();
        let agent = "active-state-6083";
        seed_isomorphic_6083_server_ops_fixture(&host, agent, "del-active-state-6083");
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(mutate_sql, [])
            .unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(
            !inspect.diagnostic.safe_to_repair,
            "case={case} must not be safe_to_repair"
        );
        assert!(inspect.diagnostic.confirmation_token.is_none());
        assert!(
            inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == "deleted_cleanup_unsettled_agent_state"),
            "case={case} blockers={:?}",
            inspect.diagnostic.blockers
        );
        let req = repair_request_from(&inspect, true);
        assert!(host
            .apply_deletion_repair(agent, "operator", &req)
            .await
            .is_err());
        let cap_rules_still: i64 = host
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM agent_capability_policy_rules WHERE agent_id = ?1",
                [agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cap_rules_still, 12, "case={case} must leave 0 partial writes");
    }

    // 2. Same-count replacement of a policy rule row after preview invalidates token.
    {
        let (_home, host) = test_host();
        let agent = "swap-policy-6083";
        seed_isomorphic_6083_server_ops_fixture(&host, agent, "del-swap-policy-6083");
        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(inspect.diagnostic.safe_to_repair);
        let stale_req = repair_request_from(&inspect, true);

        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE agent_capability_policy_rules
                 SET effect = 'deny'
                 WHERE agent_id = ?1 AND revision = 3 AND rule_index = 5",
                [agent],
            )
            .unwrap();
        let err = host
            .apply_deletion_repair(agent, "operator", &stale_req)
            .await
            .expect_err("same-count policy rule mutation must invalidate token");
        assert!(matches!(err, PublicAgentError::StaleRepairEvidence { .. }));
        let still_12: i64 = host
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM agent_capability_policy_rules WHERE agent_id = ?1",
                [agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_12, 12);
    }

    // 3. Mixed non-sealed residue (`messages` + `conversation_input_assignments` +
    //    disallowed `audit_events`) lists ALL hit blocking tables in one preview
    //    and fast-fails before scanning `provider_recovery_episodes` / `dispatch_memory_auto_commands`.
    {
        let (_home, host) = test_host();
        let agent = "mixed-fast-fail-6083";
        seed_isomorphic_6083_server_ops_fixture(&host, agent, "del-mixed-6083");
        host.runtime_db()
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO messages
                       (evidence_id, agent_id, created_at, kind, preview, payload_json)
                     VALUES ('msg-6083', ?1, '2026-10-22T04:00:00Z', 'user_input',
                             'CONVERSATION_SECRET_6083', json_object('agent_id', ?1))",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO conversation_input_assignments
                       (message_id, agent_id, turn_id, revision, assigned_at)
                     VALUES ('msg-6083', ?1, 'turn-1', 1, '2026-10-22T04:00:00Z')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO audit_events
                       (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
                     VALUES ('evt_turn_done', 99, ?1, 'turn_completed', '2026-10-22T04:00:00Z', '{}')",
                    [agent],
                )?;
                // Rename `provider_recovery_episodes` temporarily to prove fast-fail
                // never touches unindexed recovery/auto-command scans when indexed
                // private tables already block `finish_deleted_cleanup`.
                tx.execute_batch(
                    "ALTER TABLE provider_recovery_episodes RENAME TO provider_recovery_episodes_must_not_scan;",
                )?;
                Ok(())
            })
            .unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(!inspect.diagnostic.safe_to_repair);
        assert!(inspect.diagnostic.confirmation_token.is_none());
        for expected_blocker in [
            "private_history_residue:messages",
            "private_history_residue:conversation_input_assignments",
            "private_history_residue:audit_events",
        ] {
            assert!(
                inspect
                    .diagnostic
                    .blockers
                    .iter()
                    .any(|b| b == expected_blocker),
                "missing {expected_blocker} in {:?}",
                inspect.diagnostic.blockers
            );
        }
        assert!(!serde_json::to_string(&inspect)
            .unwrap()
            .contains("CONVERSATION_SECRET_6083"));
    }
}

#[tokio::test]
async fn agent_state_writes_fenced_after_deleted_and_across_reincarnation() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let agent = "fenced-state-6083";

    seed_isomorphic_6083_server_ops_fixture(&host, agent, "del-fence-6083");

    // 1. Even while a legacy `agent_states` row still exists on a `Deleted`
    //    tombstone with a stopped (`NeedsAttention`) job, ordinary writers
    //    cannot update `agent_states` after `deleted_at`.
    let mut late_update = crate::types::AgentState::new(agent);
    late_update.status = crate::types::AgentStatus::Stopped;
    late_update.turn_index = 5;
    let err = db
        .transaction(|tx| crate::runtime_db::evidence::upsert_agent_state_tx(tx, &late_update))
        .expect_err("must reject agent_states update on stopped Deleted tombstone");
    assert!(
        err.to_string().contains("agent_cleanup_fenced"),
        "unexpected error: {err:#}"
    );

    // 2. Finish sealed cleanup so `agent_states` is purged and `CleanupProof` is minted.
    let inspect = host.inspect_deletion_repair(agent).await.unwrap();
    let req = repair_request_from(&inspect, true);
    host.apply_deletion_repair(agent, "operator", &req)
        .await
        .unwrap();
    assert!(db.agent_states().latest(agent).unwrap().is_none());

    // 3. After `Deleted` + `CleanupProof`, inserting/backfilling `agent_states`
    //    is strictly rejected.
    let err_insert = db
        .transaction(|tx| crate::runtime_db::evidence::upsert_agent_state_tx(tx, &late_update))
        .expect_err("must reject post-Deleted agent_states backfill");
    assert!(err_insert.to_string().contains("agent_cleanup_fenced"));
    assert!(db.agent_states().latest(agent).unwrap().is_none());

    // 4. Recreate same ID (`incarnation = 3`, `turn_index = 0`); a stale writer
    //    carrying old `incarnation = 2` (even with higher `turn_index = 42`)
    //    cannot overwrite the reincarnated incarnation's `AgentState`.
    let recreated = host
        .create_public_named_agent(agent, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.incarnation, 3);
    let fresh_state = db.agent_states().latest(agent).unwrap().unwrap();
    assert_eq!(fresh_state.turn_index, 0);

    let stale_cmd = crate::runtime_db::projection_recovery::ProjectionRecoveryCommand {
        agent_id: agent.to_owned(),
        expected_incarnation: Some(2),
        expected_agent_state: Box::new(fresh_state.clone()),
        old_execution_root_id: "git_worktree_root:ws:missing".into(),
        data_dir: host.config().data_dir.clone(),
        unavailable_reason: Some("directory_missing".into()),
        audit_event: crate::types::AuditEvent::legacy(
            "projection_recovered_to_agent_home",
            serde_json::json!({}),
        ),
    };
    let stale_err = db
        .commit_projection_recovery(&stale_cmd)
        .expect_err("stale incarnation projection recovery must fail closed");
    assert!(stale_err
        .to_string()
        .contains("incarnation is no longer current"));
    assert_eq!(db.agent_states().latest(agent).unwrap(), Some(fresh_state));
}

async fn park_child_at_post_index_home(
    host: &RuntimeHost,
    agent_id: &str,
) -> (AgentIdentityRecord, AgentDeletionJob) {
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(host, agent_id);
    let tmp_checkout = host.agent_data_dir(agent_id).join("tmp/linked");
    fs::create_dir_all(&tmp_checkout).unwrap();
    fs::write(tmp_checkout.join(".git"), "gitdir: /tmp/external-gitdir\n").unwrap();
    let job = host
        .begin_parent_agent_deletion(&parent, agent_id, child.incarnation)
        .await
        .unwrap();
    assert!(host.execute_deletion_job(job.clone()).await.is_err());
    (child, job)
}

#[tokio::test]
async fn deletion_repair_preflights_archive_and_converges_pre_5939_connector_audits_and_purged_quiesce(
) {
    // Part 1: `Archive`-stopped job (`settled=true, purged=false`, like 36a32b)
    // runs `check_index_pre_purge_readiness_tx` during dry-run instead of returning
    // false `safe_to_repair = true` when ownership is broken.
    {
        let (_home, host) = test_host();
        let db = host.runtime_db();
        let agent = "archive-preflight-36a32b";
        let child = retained_cleanup_fixture(&host, agent);
        let (_, mut job, _) = host
            .begin_public_agent_deletion(agent, false, "operator")
            .await
            .unwrap();
        crate::runtime_db::agent_deletion_cleanup::settle_execution(
            db,
            agent,
            child.incarnation,
            Utc::now(),
        )
        .unwrap();
        job.phase = AgentDeletionPhase::Archive;
        job.status = AgentDeletionStatus::Quarantined;
        job.archive_path = Some(host.config().data_dir.join("archives/36a32b.tar.gz"));
        db.transaction(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO deletion_handoffs
                   (deletion_id, agent_id, incarnation, policy_version, handed_off_at,
                    identity_status, identity_phase)
                 VALUES (?1, ?2, ?3, 2, ?4, 'quarantined', 'archive')",
                rusqlite::params![
                    job.deletion_id,
                    agent,
                    child.incarnation,
                    Utc::now().to_rfc3339()
                ],
            )?;
            // Inject shared ownership residue (`work_item_delegations`) that blocks `export_private_history` at Archive.
            tx.execute(
                "INSERT INTO work_item_delegations
                   (delegation_id, parent_agent_id, parent_work_item_id,
                    child_agent_id, child_work_item_id, state,
                    created_at, updated_at, payload_json)
                 VALUES ('del-archive-36a32b', 'foreign-parent', 'wi-p1',
                         ?1, 'wi-c1', 'open', ?2, ?2, '{}')",
                rusqlite::params![agent, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();
        db.agent_deletions().update(&job).unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(
            !inspect.diagnostic.safe_to_repair,
            "Archive job with unresolved ownership must not report safe_to_repair=true: {:?}",
            inspect.diagnostic
        );
        assert!(inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "private_history_ownership_unresolved"));
    }

    // Part 2: Pre-#5939 target-scoped control-plane connector audits (`connector_binding_write`,
    // `connector_write_outcome`, `connector_sync`) on `purged=true` jobs (`925bca` / `3fb1ca`)
    // re-home losslessly to host scope (`agent_id IS NULL`), while uncorrelated
    // `connector_write_outcome` fails closed.
    {
        let (_home, host) = test_host();
        let db = host.runtime_db();
        let agent = "connector-audit-925bca";
        let (child, job) = park_child_at_post_index_home(&host, agent).await;
        let now = Utc::now();

        let mut bind_evt = crate::types::AuditEvent::legacy(
            "connector_binding_write",
            serde_json::json!({
                "source": "operator",
                "agent_id": agent,
                "connector_id": "github-inbox",
                "operation": "unbind",
                "tools": ["*"],
                "events": [],
                "event_scopes": [],
                "result": "prepared",
            }),
        );
        bind_evt.id = "evt_conn_unbind_925bca".into();
        bind_evt.created_at = now;

        let mut outcome_evt = crate::types::AuditEvent::legacy(
            "connector_write_outcome",
            serde_json::json!({
                "prepared_event_id": bind_evt.id,
                "result": "applied",
                "durability": "confirmed",
            }),
        );
        outcome_evt.id = "evt_conn_outcome_925bca".into();
        outcome_evt.created_at = now;

        let mut sync_evt = crate::types::AuditEvent::legacy(
            "connector_sync",
            serde_json::json!({
                "source": "operator",
                "agent_id": agent,
                "connector_id": "github-inbox",
                "operation": "sync",
                "result": "started",
            }),
        );
        sync_evt.id = "evt_conn_sync_925bca".into();
        sync_evt.created_at = now;

        db.transaction(|tx| {
            for (seq, evt) in [(1_i64, &bind_evt), (2_i64, &outcome_evt), (3_i64, &sync_evt)] {
                let mut stored = evt.clone();
                stored.event_seq = seq as u64;
                tx.execute(
                    "INSERT INTO audit_events
                       (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                    rusqlite::params![
                        stored.id,
                        seq,
                        agent,
                        stored.kind,
                        stored.created_at.to_rfc3339(),
                        serde_json::to_string(&stored)?,
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();

        let inspect = host.inspect_deletion_repair(agent).await.unwrap();
        assert!(
            inspect.diagnostic.safe_to_repair,
            "blockers={:?}",
            inspect.diagnostic.blockers
        );
        let req = repair_request_from(&inspect, true);
        let applied = host
            .apply_deletion_repair(agent, "operator", &req)
            .await
            .unwrap();
        assert!(applied.applied);

        let (target_rows, host_rehomed): (i64, i64) = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1),
                    (SELECT COUNT(*) FROM audit_events
                     WHERE agent_id IS NULL
                       AND audit_event_id IN ('evt_conn_unbind_925bca', 'evt_conn_outcome_925bca', 'evt_conn_sync_925bca'))",
                [agent],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(target_rows, 0);
        assert_eq!(host_rehomed, 3);

        // Remove the linked checkout blocking Home and drive the job to completion.
        let _ = fs::remove_dir_all(host.agent_data_dir(agent).join("tmp/linked"));
        let pending = db
            .agent_deletions()
            .latest_for_agent(agent)
            .unwrap()
            .unwrap();
        host.execute_deletion_job(pending).await.unwrap();
        assert_eq!(
            db.agent_deletions()
                .latest_for_agent(agent)
                .unwrap()
                .unwrap()
                .status,
            AgentDeletionStatus::Completed
        );
        let _ = (child, job);
    }

    // Part 3: Uncorrelated `connector_write_outcome` fails closed with `unproven_private_audit_residue`,
    // and a `Delete`-mode job regressed to `Quiesce` with `purged=true` (`96a921`) fast-forwards
    // cleanly to `Index -> Home -> Finalize -> Completed` without writing new target-scoped
    // `deletion_quiesce` rows.
    {
        let (_home, host) = test_host();
        let db = host.runtime_db();
        let bad_agent = "uncorrelated-outcome-925bca";
        let (_bad_child, _bad_job) = park_child_at_post_index_home(&host, bad_agent).await;
        let mut orphan_outcome = crate::types::AuditEvent::legacy(
            "connector_write_outcome",
            serde_json::json!({
                "prepared_event_id": "nonexistent_prepared_id",
                "result": "applied",
                "durability": "confirmed",
            }),
        );
        orphan_outcome.id = "evt_orphan_outcome".into();
        orphan_outcome.event_seq = 1;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES (?1, 1, ?2, 'connector_write_outcome', ?3, ?4, NULL)",
                rusqlite::params![
                    orphan_outcome.id,
                    bad_agent,
                    orphan_outcome.created_at.to_rfc3339(),
                    serde_json::to_string(&orphan_outcome)?,
                ],
            )?;
            Ok(())
        })
        .unwrap();
        let bad_inspect = host.inspect_deletion_repair(bad_agent).await.unwrap();
        assert!(!bad_inspect.diagnostic.safe_to_repair);
        assert!(bad_inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "unproven_private_audit_residue"));

        // Regressed `Delete`-mode job at `Quiesce` with `purged=true` + proven connector audits (`96a921`).
        let q_agent = "quiesce-purged-96a921";
        let (_q_child, mut q_job) = park_child_at_post_index_home(&host, q_agent).await;
        let _ = fs::remove_dir_all(host.agent_data_dir(q_agent).join("tmp/linked"));
        let mut q_bind = crate::types::AuditEvent::legacy(
            "connector_binding_write",
            serde_json::json!({
                "source": "operator",
                "agent_id": q_agent,
                "connector_id": "github-inbox",
                "operation": "unbind",
                "tools": ["*"],
                "events": [],
                "event_scopes": [],
                "result": "prepared",
            }),
        );
        q_bind.id = "evt_q_bind_96a921".into();
        q_bind.event_seq = 1;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES (?1, 1, ?2, 'connector_binding_write', ?3, ?4, NULL)",
                rusqlite::params![
                    q_bind.id,
                    q_agent,
                    q_bind.created_at.to_rfc3339(),
                    serde_json::to_string(&q_bind)?,
                ],
            )?;
            Ok(())
        })
        .unwrap();
        q_job.mode = crate::types::AgentDeletionMode::Delete;
        q_job.phase = AgentDeletionPhase::Quiesce;
        q_job.status = AgentDeletionStatus::Pending;
        db.agent_deletions().update(&q_job).unwrap();

        host.execute_deletion_job(q_job).await.unwrap();
        let finished = db
            .agent_deletions()
            .latest_for_agent(q_agent)
            .unwrap()
            .unwrap();
        assert_eq!(finished.status, AgentDeletionStatus::Completed);
        let q_target_audits: i64 = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
                [q_agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(q_target_audits, 0);
    }

    // Part 4: Host-scoped `connector_binding_write` correlation enforces full
    // structural parity (`result == "prepared"`, `operation`, exact 8 keys) and
    // timestamp window `identity.created_at <= prepared.created_at <= outcome.created_at`:
    //   (a) previous-incarnation same-name host `connector_binding_write` stays blocked (0 migration);
    //   (b) missing-field or non-prepared host `connector_binding_write` stays blocked (0 migration);
    //   (c) inverted `prepared.created_at > outcome.created_at` stays blocked (0 migration);
    //   (d) current-incarnation valid host `connector_binding_write` converges cleanly.
    {
        let (_home, host) = test_host();
        let db = host.runtime_db();

        // (a) Same-name previous-incarnation host-scoped `connector_binding_write`.
        let reincarnated_agent = "host-corr-prev-incarnation";
        let (reincarnated_id, _reincarnated_job) =
            park_child_at_post_index_home(&host, reincarnated_agent).await;
        let prev_incarnation_ts = reincarnated_id.created_at - chrono::Duration::seconds(30);
        let outcome_ts = reincarnated_id.created_at + chrono::Duration::seconds(2);

        let mut old_host_bind = crate::types::AuditEvent::legacy(
            "connector_binding_write",
            serde_json::json!({
                "source": "operator",
                "agent_id": reincarnated_agent,
                "connector_id": "github-inbox",
                "operation": "bind",
                "tools": ["*"],
                "events": [],
                "event_scopes": [],
                "result": "prepared",
            }),
        );
        old_host_bind.id = "evt_old_incarnation_host_bind".into();
        old_host_bind.event_seq = 9001;
        old_host_bind.created_at = prev_incarnation_ts;

        let mut cur_target_outcome = crate::types::AuditEvent::legacy(
            "connector_write_outcome",
            serde_json::json!({
                "prepared_event_id": old_host_bind.id,
                "result": "applied",
                "durability": "confirmed",
            }),
        );
        cur_target_outcome.id = "evt_cur_outcome_pointing_to_old_host".into();
        cur_target_outcome.event_seq = 1;
        cur_target_outcome.created_at = outcome_ts;

        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES (?1, ?2, NULL, 'connector_binding_write', ?3, ?4, NULL)",
                rusqlite::params![
                    old_host_bind.id,
                    old_host_bind.event_seq as i64,
                    old_host_bind.created_at.to_rfc3339(),
                    serde_json::to_string(&old_host_bind)?,
                ],
            )?;
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES (?1, 1, ?2, 'connector_write_outcome', ?3, ?4, NULL)",
                rusqlite::params![
                    cur_target_outcome.id,
                    reincarnated_agent,
                    cur_target_outcome.created_at.to_rfc3339(),
                    serde_json::to_string(&cur_target_outcome)?,
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let prev_inspect = host
            .inspect_deletion_repair(reincarnated_agent)
            .await
            .unwrap();
        assert!(
            !prev_inspect.diagnostic.safe_to_repair,
            "previous-incarnation host prepared event must not satisfy current outcome: {:?}",
            prev_inspect.diagnostic
        );
        assert!(prev_inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "unproven_private_audit_residue"));
        assert!(host
            .apply_deletion_repair(
                reincarnated_agent,
                "operator",
                &repair_request_from(&prev_inspect, true)
            )
            .await
            .is_err());
        assert!(
            !crate::runtime_db::agent_deletion_repair::rehome_proven_post_purge_target_audits(
                db,
                reincarnated_agent
            )
            .unwrap()
        );
        let prev_target_count: i64 = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
                [reincarnated_agent],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            prev_target_count, 1,
            "must not migrate cross-incarnation outcome"
        );

        // (b) Missing-field (`result` / `operation` omitted) & inverted-order (`prepared > outcome`)
        //     host-scoped `connector_binding_write` rows both stay blocked with 0 migration.
        for (suffix, host_data, prepared_offset_secs, outcome_offset_secs) in [
            (
                "missing-fields",
                serde_json::json!({
                    "source": "operator",
                    "agent_id": "host-corr-missing-fields",
                    "connector_id": "github-inbox",
                }),
                1_i64,
                3_i64,
            ),
            (
                "inverted-time",
                serde_json::json!({
                    "source": "operator",
                    "agent_id": "host-corr-inverted-time",
                    "connector_id": "github-inbox",
                    "operation": "unbind",
                    "tools": ["*"],
                    "events": [],
                    "event_scopes": [],
                    "result": "prepared",
                }),
                5_i64,
                2_i64,
            ),
        ] {
            let bad_host_agent = format!("host-corr-{suffix}");
            let (bad_id, _bad_job) = park_child_at_post_index_home(&host, &bad_host_agent).await;
            let mut host_bind =
                crate::types::AuditEvent::legacy("connector_binding_write", host_data);
            host_bind.id = format!("evt_host_bind_{suffix}");
            host_bind.event_seq = if suffix == "missing-fields" {
                9002
            } else {
                9003
            };
            host_bind.created_at =
                bad_id.created_at + chrono::Duration::seconds(prepared_offset_secs);

            let mut target_outcome = crate::types::AuditEvent::legacy(
                "connector_write_outcome",
                serde_json::json!({
                    "prepared_event_id": host_bind.id,
                    "result": "applied",
                    "durability": "confirmed",
                }),
            );
            target_outcome.id = format!("evt_target_outcome_{suffix}");
            target_outcome.event_seq = 1;
            target_outcome.created_at =
                bad_id.created_at + chrono::Duration::seconds(outcome_offset_secs);

            db.transaction(|tx| {
                tx.execute(
                    "INSERT INTO audit_events
                       (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                     VALUES (?1, ?2, NULL, 'connector_binding_write', ?3, ?4, NULL)",
                    rusqlite::params![
                        host_bind.id,
                        host_bind.event_seq as i64,
                        host_bind.created_at.to_rfc3339(),
                        serde_json::to_string(&host_bind)?,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO audit_events
                       (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                     VALUES (?1, 1, ?2, 'connector_write_outcome', ?3, ?4, NULL)",
                    rusqlite::params![
                        target_outcome.id,
                        bad_host_agent,
                        target_outcome.created_at.to_rfc3339(),
                        serde_json::to_string(&target_outcome)?,
                    ],
                )?;
                Ok(())
            })
            .unwrap();

            let bad_inspect = host.inspect_deletion_repair(&bad_host_agent).await.unwrap();
            assert!(
                !bad_inspect.diagnostic.safe_to_repair,
                "case={suffix} must stay blocked: {:?}",
                bad_inspect.diagnostic
            );
            assert!(bad_inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == "unproven_private_audit_residue"));
            assert!(host
                .apply_deletion_repair(
                    &bad_host_agent,
                    "operator",
                    &repair_request_from(&bad_inspect, true)
                )
                .await
                .is_err());
            assert!(
                !crate::runtime_db::agent_deletion_repair::rehome_proven_post_purge_target_audits(
                    db,
                    &bad_host_agent
                )
                .unwrap()
            );
            let still_target: i64 = db
                .connection()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
                    [&bad_host_agent],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(still_target, 1, "case={suffix} must leave 0 migrations");
        }

        // (c) Target-scoped `connector_binding_write` with `prepared.created_at > outcome.created_at`
        //     also stays blocked with 0 migrations.
        {
            let inv_target_agent = "target-corr-inverted-time";
            let (inv_id, _inv_job) = park_child_at_post_index_home(&host, inv_target_agent).await;
            let mut target_bind = crate::types::AuditEvent::legacy(
                "connector_binding_write",
                serde_json::json!({
                    "source": "operator",
                    "agent_id": inv_target_agent,
                    "connector_id": "github-inbox",
                    "operation": "unbind",
                    "tools": ["*"],
                    "events": [],
                    "event_scopes": [],
                    "result": "prepared",
                }),
            );
            target_bind.id = "evt_target_bind_inverted".into();
            target_bind.event_seq = 1;
            target_bind.created_at = inv_id.created_at + chrono::Duration::seconds(5);

            let mut target_outcome = crate::types::AuditEvent::legacy(
                "connector_write_outcome",
                serde_json::json!({
                    "prepared_event_id": target_bind.id,
                    "result": "applied",
                    "durability": "confirmed",
                }),
            );
            target_outcome.id = "evt_target_outcome_inverted".into();
            target_outcome.event_seq = 2;
            target_outcome.created_at = inv_id.created_at + chrono::Duration::seconds(2);

            db.transaction(|tx| {
                for (seq, evt) in [(1_i64, &target_bind), (2_i64, &target_outcome)] {
                    tx.execute(
                        "INSERT INTO audit_events
                           (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                        rusqlite::params![
                            evt.id,
                            seq,
                            inv_target_agent,
                            evt.kind,
                            evt.created_at.to_rfc3339(),
                            serde_json::to_string(evt)?,
                        ],
                    )?;
                }
                Ok(())
            })
            .unwrap();

            let inv_inspect = host
                .inspect_deletion_repair(inv_target_agent)
                .await
                .unwrap();
            assert!(!inv_inspect.diagnostic.safe_to_repair);
            assert!(inv_inspect
                .diagnostic
                .blockers
                .iter()
                .any(|b| b == "unproven_private_audit_residue"));
            assert!(
                !crate::runtime_db::agent_deletion_repair::rehome_proven_post_purge_target_audits(
                    db,
                    inv_target_agent
                )
                .unwrap()
            );
        }

        // (d) Current-incarnation valid host-scoped `connector_binding_write`
        //     (`identity.created_at <= prepared.created_at <= outcome.created_at`)
        //     converges cleanly and completes deletion.
        let ok_host_agent = "host-corr-valid-current";
        let (ok_id, _ok_job) = park_child_at_post_index_home(&host, ok_host_agent).await;
        let mut valid_host_bind = crate::types::AuditEvent::legacy(
            "connector_binding_write",
            serde_json::json!({
                "source": "operator",
                "agent_id": ok_host_agent,
                "connector_id": "github-inbox",
                "operation": "unbind",
                "tools": ["*"],
                "events": [],
                "event_scopes": [],
                "result": "prepared",
            }),
        );
        valid_host_bind.id = "evt_valid_host_bind_current".into();
        valid_host_bind.event_seq = 9004;
        valid_host_bind.created_at = ok_id.created_at + chrono::Duration::seconds(1);

        let mut valid_target_outcome = crate::types::AuditEvent::legacy(
            "connector_write_outcome",
            serde_json::json!({
                "prepared_event_id": valid_host_bind.id,
                "result": "applied",
                "durability": "confirmed",
            }),
        );
        valid_target_outcome.id = "evt_valid_target_outcome_current".into();
        valid_target_outcome.event_seq = 1;
        valid_target_outcome.created_at = ok_id.created_at + chrono::Duration::seconds(2);

        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES (?1, ?2, NULL, 'connector_binding_write', ?3, ?4, NULL)",
                rusqlite::params![
                    valid_host_bind.id,
                    valid_host_bind.event_seq as i64,
                    valid_host_bind.created_at.to_rfc3339(),
                    serde_json::to_string(&valid_host_bind)?,
                ],
            )?;
            tx.execute(
                "INSERT INTO audit_events
                   (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
                 VALUES (?1, 1, ?2, 'connector_write_outcome', ?3, ?4, NULL)",
                rusqlite::params![
                    valid_target_outcome.id,
                    ok_host_agent,
                    valid_target_outcome.created_at.to_rfc3339(),
                    serde_json::to_string(&valid_target_outcome)?,
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let ok_inspect = host.inspect_deletion_repair(ok_host_agent).await.unwrap();
        assert!(
            ok_inspect.diagnostic.safe_to_repair,
            "valid current-incarnation host prepared event must allow repair: {:?}",
            ok_inspect.diagnostic
        );
        let ok_applied = host
            .apply_deletion_repair(
                ok_host_agent,
                "operator",
                &repair_request_from(&ok_inspect, true),
            )
            .await
            .unwrap();
        assert!(ok_applied.applied);
        let (ok_target_rows, ok_host_rows): (i64, i64) = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1),
                    (SELECT COUNT(*) FROM audit_events
                     WHERE agent_id IS NULL
                       AND audit_event_id IN ('evt_valid_host_bind_current', 'evt_valid_target_outcome_current'))",
                [ok_host_agent],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ok_target_rows, 0);
        assert_eq!(ok_host_rows, 2);

        let _ = fs::remove_dir_all(host.agent_data_dir(ok_host_agent).join("tmp/linked"));
        let ok_pending = db
            .agent_deletions()
            .latest_for_agent(ok_host_agent)
            .unwrap()
            .unwrap();
        host.execute_deletion_job(ok_pending).await.unwrap();
        assert_eq!(
            db.agent_deletions()
                .latest_for_agent(ok_host_agent)
                .unwrap()
                .unwrap()
                .status,
            AgentDeletionStatus::Completed
        );
    }
}
