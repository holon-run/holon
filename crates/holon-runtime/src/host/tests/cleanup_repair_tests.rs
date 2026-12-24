use super::*;
use crate::types::AgentDeletionMode;

const ID: &str = "repair-recreation";
const PROOF: &str = "agent_deletion_cleanup:repair-recreation";

fn job(host: &RuntimeHost) -> AgentDeletionJob {
    host.runtime_db()
        .agent_deletions()
        .latest_for_agent(ID)
        .unwrap()
        .unwrap()
}

fn tombstone(host: &RuntimeHost) -> AgentIdentityRecord {
    let identity = host
        .runtime_db()
        .agent_identities()
        .latest(ID)
        .unwrap()
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(identity.incarnation, 2);
    identity
}

async fn completed_repair(host: &RuntimeHost) -> AgentDeletionJob {
    for _ in 1..=2 {
        identity_owner_deleted_fixture(host, ID).await;
    }
    let (_, repair, created) = host
        .runtime_db()
        .agent_deletions()
        .begin(ID, tombstone(host).revision, "legacy_scan", false)
        .unwrap();
    assert!(created);
    host.execute_deletion_job(repair).await.unwrap();
    let completed = job(host);
    assert_eq!(completed.mode, AgentDeletionMode::CleanupRepair);
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    completed
}

fn remove_proof(host: &RuntimeHost) {
    assert_eq!(
        host.runtime_db()
            .connection()
            .unwrap()
            .execute("DELETE FROM runtime_metadata WHERE key = ?1", [PROOF])
            .unwrap(),
        1
    );
}

async fn rejected(host: &RuntimeHost) -> ToolError {
    host.create_public_named_agent(ID, None, None, None)
        .await
        .unwrap_err()
        .downcast::<ToolError>()
        .unwrap()
}

#[tokio::test]
async fn cleanup_repair_missing_proof_admits_once_then_recreates_without_private_history() {
    let (_home, host) = test_host();
    let old = completed_repair(&host).await;
    remove_proof(&host);
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO audit_events(audit_event_id, agent_id, kind, created_at, data_json)
         VALUES ('old-private', ?1, 'private', ?2, '{}')",
            rusqlite::params![ID, old.created_at.to_rfc3339()],
        )
        .unwrap();
    assert_eq!(
        host.scan_legacy_deletion_residue_batch()
            .await
            .unwrap()
            .created,
        0
    );
    assert_eq!(job(&host), old);

    let (a, b) = tokio::join!(rejected(&host), rejected(&host));
    let (started, reused) = if a.kind == "deletion_cleanup_repair_started" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(started.kind, "deletion_cleanup_repair_started");
    assert_eq!(reused.kind, "deletion_incomplete");
    let pending = job(&host);
    assert_ne!(pending.deletion_id, old.deletion_id);
    assert_eq!(pending.mode, AgentDeletionMode::CleanupRepair);
    assert_eq!(pending.status, AgentDeletionStatus::Pending);
    for response in [started, reused, rejected(&host).await] {
        assert_eq!(
            response.details.unwrap()["deletion_id"],
            pending.deletion_id
        );
    }
    assert_eq!(job(&host), pending);
    tombstone(&host);
    host.execute_deletion_job(pending.clone()).await.unwrap();
    assert_eq!(job(&host).status, AgentDeletionStatus::Completed);
    let recreated = host
        .create_public_named_agent(ID, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.incarnation, 3);
    let db = host.runtime_db().connection().unwrap();
    let (old_count, boundary): (i64, String) = db
        .query_row(
            "SELECT (SELECT COUNT(*) FROM audit_events WHERE audit_event_id = 'old-private'),
                json_extract(data_json, '$.data.deletion_id')
         FROM audit_events WHERE agent_id = ?1 AND kind = 'agent_recreated'
           AND json_extract(data_json, '$.data.incarnation') = 3",
            [ID],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(old_count, 0);
    assert_eq!(boundary, pending.deletion_id);
}

#[tokio::test]
async fn cleanup_repair_current_proof_keeps_completed_job() {
    let (_home, host) = test_host();
    let old = completed_repair(&host).await;
    let new = host
        .create_public_named_agent(ID, None, None, None)
        .await
        .unwrap();
    assert_eq!(new.identity.incarnation, 3);
    assert_eq!(job(&host), old);
}

#[tokio::test]
async fn cleanup_repair_incomplete_proof_does_not_loop_after_explicit_repair() {
    let (_home, host) = test_host();
    completed_repair(&host).await;
    let incomplete = || {
        host.runtime_db().connection().unwrap().execute(
            "UPDATE runtime_metadata SET value = json_set(value, '$.purged', json('false')) WHERE key = ?1",
            [PROOF],
        ).unwrap();
    };
    incomplete();
    assert_eq!(
        rejected(&host).await.kind,
        "deletion_cleanup_repair_started"
    );
    host.execute_deletion_job(job(&host)).await.unwrap();
    let finished = job(&host);
    assert_eq!(finished.status, AgentDeletionStatus::Completed);
    incomplete();
    let blocked = rejected(&host).await;
    assert_eq!(blocked.kind, "deletion_incomplete");
    assert!(!blocked.retryable);
    assert!(blocked.recovery_hint.is_some());
    assert_eq!(job(&host), finished);
    tombstone(&host);
}

#[tokio::test]
async fn cleanup_repair_rejects_unreadable_proof_wrong_incarnation_and_ambiguous_owner() {
    let (_home, host) = test_host();
    let old = completed_repair(&host).await;
    for value in ["{", r#"{"incarnation":1,"settled":true,"purged":true}"#] {
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE runtime_metadata SET value = ?1 WHERE key = ?2",
                [value, PROOF],
            )
            .unwrap();
        let blocked = rejected(&host).await;
        assert_eq!(blocked.kind, "deletion_incomplete");
        assert!(blocked.recovery_hint.is_some());
        assert_eq!(job(&host), old);
        tombstone(&host);
    }
    remove_proof(&host);
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(ID))
        .unwrap();
    host.runtime_db().connection().unwrap().execute(
        "UPDATE agent_bootstraps SET payload_json = json_set(payload_json, '$.agent_id', 'other') WHERE agent_id = ?1",
        [ID],
    ).unwrap();
    let blocked = rejected(&host).await;
    assert_eq!(blocked.kind, "deletion_incomplete");
    assert!(blocked.message.contains("ownership"));
    assert_eq!(job(&host), old);
    tombstone(&host);
}

#[tokio::test]
async fn cleanup_repair_scanner_defers_repairable_proof_across_repeats_and_parks_post_explicit_loss(
) {
    let (_home, host) = test_host();
    let old = completed_repair(&host).await;
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE runtime_metadata SET value = json_set(value, '$.purged', json('false')) WHERE key = ?1",
            [PROOF],
        )
        .unwrap();

    // Repeated residue scans (wrapping the scan cursor across multiple full
    // passes) must leave a same-incarnation incomplete-proof Completed
    // CleanupRepair untouched (no park, no nested job, no fake verified).
    for _ in 0..4 {
        let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
        assert_eq!(outcome.created, 0);
        let current = job(&host);
        assert_eq!(current, old);
        assert!(current.residue_verified_at.is_none());
    }

    // Explicit recreation validates ownership in its writer transaction and
    // admits exactly one repair under concurrency.
    let (a, b) = tokio::join!(rejected(&host), rejected(&host));
    let (started, reused) = if a.kind == "deletion_cleanup_repair_started" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(started.kind, "deletion_cleanup_repair_started");
    assert_eq!(reused.kind, "deletion_incomplete");
    let explicit = job(&host);
    assert_eq!(
        explicit.requested_by,
        crate::runtime_db::repositories::RECREATION_PROOF_REPAIR_REQUESTER
    );
    host.execute_deletion_job(explicit.clone()).await.unwrap();
    let completed_explicit = job(&host);
    assert_eq!(completed_explicit.status, AgentDeletionStatus::Completed);

    // After the explicit repair succeeds with a valid proof, scanning marks
    // `residue_verified_at` and stops without looping.
    while host
        .scan_legacy_deletion_residue_batch()
        .await
        .unwrap()
        .cursor
        .is_some()
    {}
    let verified_scan = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(verified_scan.created, 0);
    assert!(job(&host).residue_verified_at.is_some());

    // If proof goes missing again AFTER an explicit recreation repair already
    // completed, background scanning must park it in NeedsAttention instead of
    // deferring forever.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_deletion_jobs SET payload_json = json_remove(payload_json, '$.residue_verified_at') WHERE agent_id = ?1",
            [ID],
        )
        .unwrap();
    remove_proof(&host);
    while host
        .scan_legacy_deletion_residue_batch()
        .await
        .unwrap()
        .cursor
        .is_some()
    {}
    let _ = host.scan_legacy_deletion_residue_batch().await.unwrap();
    let parked = job(&host);
    assert_eq!(parked.deletion_id, completed_explicit.deletion_id);
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
}

#[tokio::test]
async fn cleanup_repair_scanner_still_parks_cross_incarnation_inconsistent_and_unreadable_proof() {
    for (case, proof_json) in [
        (
            "cross_incarnation",
            r#"{"incarnation":1,"settled":true,"purged":true}"#,
        ),
        (
            "inconsistent_purged_unsettled",
            r#"{"incarnation":2,"settled":false,"purged":true}"#,
        ),
        ("unreadable_json", "{"),
    ] {
        let (_home, host) = test_host();
        let old = completed_repair(&host).await;
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE runtime_metadata SET value = ?1 WHERE key = ?2",
                [proof_json, PROOF],
            )
            .unwrap();
        let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
        assert_eq!(outcome.created, 0, "{case}");
        let parked = job(&host);
        assert_eq!(parked.deletion_id, old.deletion_id, "{case}");
        assert_eq!(
            parked.status,
            AgentDeletionStatus::NeedsAttention,
            "{case}: {parked:?}"
        );
    }
}

#[tokio::test]
async fn cleanup_repair_scanner_still_parks_actual_residue_under_valid_proof() {
    let (_home, host) = test_host();
    let old = completed_repair(&host).await;
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(ID))
        .unwrap();
    let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(outcome.created, 0);
    let parked = job(&host);
    assert_eq!(parked.deletion_id, old.deletion_id);
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
}
