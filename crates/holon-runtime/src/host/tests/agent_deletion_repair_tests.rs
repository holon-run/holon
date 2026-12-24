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

fn repair_audit_count(host: &RuntimeHost, agent_id: &str) -> i64 {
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
    let audit_count = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1 AND kind = 'agent_deletion_repair'",
            [agent_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(audit_count, 1, "only the applied repair is audited");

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

    // 4. Pre-trusted-path rows stored the audit directly in data_json; they
    //    must still replay with their original audit id.
    let (row_id, raw_envelope): (String, String) = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT audit_event_id, data_json FROM audit_events
             WHERE agent_id = ?1 AND kind = 'agent_deletion_repair' ORDER BY event_seq DESC LIMIT 1",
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
