// Focused #5712 acceptance tests for historical deletion-limbo diagnosis and
// explicit repair/reconcile.

use super::*;
use crate::types::{
    AgentDeletionRepairNextAction, AgentDeletionRepairRequest, AgentDeletionRepairVerdict,
    AgentDurability,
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
async fn inspect_repair_is_repeatable_zero_side_effect_and_apply_is_idempotent_audited() {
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
        quarantine: None,
    };
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO agent_deletion_jobs (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["del-repair-1", agent_id, "quarantined", "archive", job.created_at.to_rfc3339(), job.updated_at.to_rfc3339(), serde_json::to_string(&job)?],
        )?;
        Ok(())
    }).unwrap();

    let first = host
        .inspect_deletion_repair(agent_id, "operator")
        .await
        .unwrap();
    assert!(first.dry_run && !first.applied);
    let second = host
        .inspect_deletion_repair(agent_id, "operator")
        .await
        .unwrap();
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
    let reconciled = host
        .inspect_deletion_repair(agent_id, "operator")
        .await
        .unwrap();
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
    assert_eq!(
        audit_count, 4,
        "each inspection is audited separately from the apply audit"
    );

    let _ = &mut job;
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn inspect_repair_fails_closed_when_canonical_relations_are_missing() {
    let (_home, host) = test_host();
    seed_history_limbo_identity(&host, "limbo-blocked", 1);

    let response = host
        .inspect_deletion_repair("limbo-blocked", "operator")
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
