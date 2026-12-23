//! Deterministic regression and acceptance tests for #5574:
//! Option A Workspace handoff root-registration conflict handling, immediate
//! structured `needs_attention / terminal_invariant / ownership_resolution`
//! parking, observability/count parity, and audited `retain_conflicting_root`
//! recovery.

use super::*;
use crate::types::{
    AgentDeletionFailureKind, AgentDeletionPhase, AgentDeletionRequiredInput,
    AgentDeletionResolution, AgentDeletionStatus, ExecutionRootEntry, WorkspaceOccupancyRecord,
    WorktreeArtifactMetadata, WorktreeProvenance,
};

fn seed_worktree_row(
    db: &RuntimeDb,
    col_id: &str,
    payload_id: &str,
    workspace_id: &str,
    path: &Path,
    col_removed_at: Option<&str>,
    payload_removed_at: Option<chrono::DateTime<Utc>>,
    registrar: Option<(&str, Option<u64>)>,
    authorized: Vec<String>,
) -> ExecutionRootEntry {
    let now = Utc::now();
    let entry = ExecutionRootEntry {
        execution_root_id: payload_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        filesystem_path: path.to_path_buf(),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        created_at: now - chrono::Duration::seconds(10),
        removed_at: payload_removed_at,
        worktree: registrar.map(|(agent, inc)| WorktreeArtifactMetadata {
            git_common_dir: Some(path.join(".git-common")),
            git_dir: Some(path.join(".git-dir")),
            branch: Some("test".into()),
            branch_ref: Some("refs/heads/test".into()),
            head_commit: Some("0000000000000000000000000000000000000000".into()),
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            registered_by_agent_id: Some(agent.to_owned()),
            registered_by_incarnation: inc,
            provenance: WorktreeProvenance::RuntimeCreated,
            authorized_agent_ids: authorized,
            generation: None,
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
    };
    let payload_json = serde_json::to_string(&entry).unwrap();
    db.transaction(|tx| {
        tx.execute(
            "INSERT OR REPLACE INTO execution_root_entries
             (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
             VALUES (?1, ?2, ?3, 'git_worktree_root', ?4, ?5, ?6)",
            rusqlite::params![
                col_id,
                workspace_id,
                path.to_str().unwrap(),
                entry.created_at.to_rfc3339(),
                col_removed_at,
                payload_json,
            ],
        )?;
        Ok(())
    })
    .unwrap();
    entry
}

fn raw_root_row(db: &RuntimeDb, col_id: &str) -> (Option<String>, String) {
    db.with_read(|conn| {
        Ok(conn.query_row(
            "SELECT removed_at, payload_json FROM execution_root_entries WHERE execution_root_id = ?1",
            [col_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })
    .unwrap()
}

fn assert_parked_conflict_parity(
    host: &RuntimeHost,
    agent_id: &str,
    expected_root_id: &str,
    expected_conflict_type: &str,
) -> crate::types::AgentDeletionJob {
    let (_, job) = host.operator_agent_deletion_status(agent_id).unwrap();
    let job = job.expect("parked deletion job");
    assert_eq!(job.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(job.phase, AgentDeletionPhase::Workspace);
    assert_eq!(
        job.failure_kind,
        Some(AgentDeletionFailureKind::TerminalInvariant)
    );
    assert_eq!(
        job.required_input,
        Some(AgentDeletionRequiredInput::OwnershipResolution)
    );
    assert_eq!(
        job.attempts, 1,
        "must park on first attempt without long retry"
    );
    assert!(
        job.next_attempt_at.is_none(),
        "parked conflict must clear next_attempt_at"
    );
    let conflict = job
        .workspace_conflict
        .as_ref()
        .expect("structured workspace_conflict diagnostic");
    assert_eq!(conflict.conflict_type, expected_conflict_type);
    assert_eq!(
        conflict.execution_root_id.as_deref(),
        Some(expected_root_id)
    );
    assert!(!conflict.next_step.is_empty());

    // Parity across count_needs_attention, list_agent_deletions, and per-agent status.
    let db = host.runtime_db();
    let count = db.agent_deletions().count_needs_attention().unwrap();
    let listed = host.operator_agent_deletions_needing_attention().unwrap();
    assert_eq!(count, listed.len());
    assert!(listed.iter().any(|j| j.deletion_id == job.deletion_id));

    // Restart must not auto-reopen or schedule the parked job.
    assert_eq!(
        db.agent_deletions()
            .recover_running_jobs(Utc::now())
            .unwrap(),
        0
    );
    assert!(db
        .agent_deletions()
        .due_jobs(Utc::now() + chrono::Duration::hours(1), 16)
        .unwrap()
        .is_empty());
    job
}

#[tokio::test]
async fn handoff_option_a_skips_proven_unrelated_anomalous_rows_untouched() {
    let (_home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "target-clean");
    let db = host.runtime_db();
    let now_ts = Utc::now().to_rfc3339();

    // 1) Unrelated row with col_removed=true, payload.removed_at=None (owned by other-agent).
    seed_worktree_row(
        db,
        "other-removed-mismatch-1",
        "other-removed-mismatch-1",
        "ws-other",
        Path::new("/tmp/other-wt-1"),
        Some(&now_ts),
        None,
        Some(("other-agent", Some(1))),
        vec!["other-agent".into()],
    );
    // 2) Unrelated row with col_removed=false, payload.removed_at=Some (owned by other-agent).
    seed_worktree_row(
        db,
        "other-removed-mismatch-2",
        "other-removed-mismatch-2",
        "ws-other",
        Path::new("/tmp/other-wt-2"),
        None,
        Some(Utc::now()),
        Some(("other-agent", Some(1))),
        vec!["other-agent".into()],
    );
    // 3) Unrelated row with col_id != payload_id (owned by other-agent, no cross-ref to target).
    seed_worktree_row(
        db,
        "other-id-col",
        "other-id-payload",
        "ws-other",
        Path::new("/tmp/other-wt-3"),
        None,
        None,
        Some(("other-agent", Some(1))),
        vec!["other-agent".into()],
    );

    let before_1 = raw_root_row(db, "other-removed-mismatch-1");
    let before_2 = raw_root_row(db, "other-removed-mismatch-2");
    let before_3 = raw_root_row(db, "other-id-col");

    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();

    let (identity, finished) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(finished.unwrap().status, AgentDeletionStatus::Completed);
    assert_eq!(db.agent_deletions().count_needs_attention().unwrap(), 0);

    // Every unrelated anomalous row must remain byte-for-byte untouched.
    assert_eq!(raw_root_row(db, "other-removed-mismatch-1"), before_1);
    assert_eq!(raw_root_row(db, "other-removed-mismatch-2"), before_2);
    assert_eq!(raw_root_row(db, "other-id-col"), before_3);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_repairs_historical_stale_tombstone_and_deletes_named_agent() {
    let (home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "stale-tombstone-target");
    let db = host.runtime_db();
    let stale_removed_at = Utc::now() - chrono::Duration::days(90);
    let stale_path = home.path().join("missing-stale-tombstone");
    assert!(!stale_path.exists());

    seed_worktree_row(
        db,
        "stale-tombstone-root",
        "stale-tombstone-root",
        "ws-stale",
        &stale_path,
        Some(&stale_removed_at.to_rfc3339()),
        None,
        None,
        Vec::new(),
    );

    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();

    let (identity, finished) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(finished.unwrap().status, AgentDeletionStatus::Completed);

    let (_, payload_json) = raw_root_row(db, "stale-tombstone-root");
    let repaired: ExecutionRootEntry = serde_json::from_str(&payload_json).unwrap();
    assert_eq!(repaired.removed_at, Some(stale_removed_at));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_option_a_parks_associated_crossref_ambiguous_and_undecodable_on_first_attempt() {
    // Subcase A: Bidirectional removed_at mismatch (col=true/payload=None and col=false/payload=Some).
    for (case_name, col_removed, payload_removed) in [
        ("col-removed-payload-active", true, false),
        ("col-active-payload-removed", false, true),
    ] {
        let (_home, host) = test_host();
        let target = retained_cleanup_fixture(&host, &format!("assoc-{case_name}"));
        let db = host.runtime_db();
        let now = Utc::now();
        let now_ts = now.to_rfc3339();
        seed_worktree_row(
            db,
            "target-root-1",
            "target-root-1",
            "ws-1",
            Path::new("/tmp/target-wt-1"),
            None,
            payload_removed.then_some(now),
            Some((&target.agent_id, Some(target.incarnation))),
            vec![target.agent_id.clone()],
        );
        // Active occupancy owned by target; must NOT be released when handoff rolls back.
        let occ = WorkspaceOccupancyRecord {
            occupancy_id: "occ-rollback-check".into(),
            execution_root_id: "target-root-1".into(),
            workspace_id: "ws-1".into(),
            holder_agent_id: target.agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: target.created_at + chrono::Duration::milliseconds(1),
            released_at: None,
        };
        db.workspace_occupancies().upsert(&occ).unwrap();
        if col_removed {
            db.transaction(|tx| {
                tx.execute(
                    "UPDATE execution_root_entries SET removed_at = ?1 WHERE execution_root_id = ?2",
                    rusqlite::params![&now_ts, "target-root-1"],
                )?;
                Ok(())
            })
            .unwrap();
        }

        let (_, job, _) = host
            .begin_public_agent_deletion(&target.agent_id, false, "operator")
            .await
            .unwrap();
        assert!(host.execute_deletion_job(job.clone()).await.is_err());

        assert_parked_conflict_parity(
            &host,
            &target.agent_id,
            "target-root-1",
            "removed_at_mismatch",
        );

        // Whole handoff rolled back: occupancy still active, zero deletion_resources rows.
        assert!(
            db.workspace_occupancies()
                .latest_all()
                .unwrap()
                .into_iter()
                .find(|o| o.occupancy_id == "occ-rollback-check")
                .unwrap()
                .released_at
                .is_none(),
            "{case_name}: occupancy must not be released on rolled-back handoff"
        );
        assert!(
            db.deletion_resource_counts(&job.deletion_id)
                .unwrap()
                .is_none(),
            "{case_name}: no handoff resources should exist after rollback"
        );
        host.shutdown().await.unwrap();
    }

    // Subcase B: Cross-referencing row (col_id = other, payload_id = target-root) owned by other-agent!
    {
        let (_home, host) = test_host();
        let target = retained_cleanup_fixture(&host, "crossref-target");
        let db = host.runtime_db();
        seed_worktree_row(
            db,
            "target-healthy-root",
            "target-healthy-root",
            "ws-1",
            Path::new("/tmp/target-healthy"),
            None,
            None,
            Some((&target.agent_id, Some(target.incarnation))),
            vec![target.agent_id.clone()],
        );
        seed_worktree_row(
            db,
            "foreign-col-id",
            "target-healthy-root",
            "ws-1",
            Path::new("/tmp/foreign-crossref"),
            None,
            None,
            Some(("other-agent", Some(1))),
            vec!["other-agent".into()],
        );

        let (_, job, _) = host
            .begin_public_agent_deletion(&target.agent_id, false, "operator")
            .await
            .unwrap();
        assert!(host.execute_deletion_job(job).await.is_err());
        let parked = assert_parked_conflict_parity(
            &host,
            &target.agent_id,
            "foreign-col-id",
            "execution_root_id_mismatch",
        );
        assert_eq!(
            parked
                .workspace_conflict
                .as_ref()
                .unwrap()
                .payload_execution_root_id
                .as_deref(),
            Some("target-healthy-root")
        );
        host.shutdown().await.unwrap();
    }

    // Subcase C: Unowned anomalous row (association unclear) -> parks as ambiguous_removed_at_mismatch.
    {
        let (_home, host) = test_host();
        let target = retained_cleanup_fixture(&host, "ambiguous-target");
        let db = host.runtime_db();
        let now_ts = Utc::now().to_rfc3339();
        seed_worktree_row(
            db,
            "unowned-mystery-root",
            "unowned-mystery-root",
            "ws-mystery",
            Path::new("/tmp/mystery-wt"),
            Some(&now_ts),
            None,
            None,
            Vec::new(),
        );

        let (_, job, _) = host
            .begin_public_agent_deletion(&target.agent_id, false, "operator")
            .await
            .unwrap();
        assert!(host.execute_deletion_job(job).await.is_err());
        assert_parked_conflict_parity(
            &host,
            &target.agent_id,
            "unowned-mystery-root",
            "ambiguous_removed_at_mismatch",
        );
        host.shutdown().await.unwrap();
    }

    // Subcase D: Undecodable payload_json -> parks immediately, NEVER leaks raw payload text!
    {
        let (_home, host) = test_host();
        let target = retained_cleanup_fixture(&host, "undecodable-target");
        let db = host.runtime_db();
        let secret_marker = "RAW_SECRET_PAYLOAD_SHOULD_NOT_LEAK_9911";
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO execution_root_entries
                 (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
                 VALUES ('corrupt-root-1', 'ws-corrupt', '/tmp/corrupt', 'git_worktree_root', ?1, NULL, ?2)",
                rusqlite::params![
                    Utc::now().to_rfc3339(),
                    format!("{{broken-json-{secret_marker}")
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let (_, job, _) = host
            .begin_public_agent_deletion(&target.agent_id, false, "operator")
            .await
            .unwrap();
        assert!(host.execute_deletion_job(job).await.is_err());
        let parked = assert_parked_conflict_parity(
            &host,
            &target.agent_id,
            "corrupt-root-1",
            "root_registration_undecodable",
        );
        let serialized = serde_json::to_string(&parked).unwrap();
        assert!(
            !serialized.contains(secret_marker),
            "raw payload must never leak into deletion diagnostics: {serialized}"
        );
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn handoff_conflict_retain_conflicting_root_recovers_idempotently_and_preserves_other_holders(
) {
    let (_home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "recover-conflict-target");
    let peer = retained_cleanup_fixture(&host, "peer-holder");
    let db = host.runtime_db();
    let now_ts = Utc::now().to_rfc3339();

    seed_worktree_row(
        db,
        "shared-conflict-root",
        "shared-conflict-root",
        "ws-shared",
        Path::new("/tmp/shared-conflict-wt"),
        None,
        None,
        Some((&target.agent_id, Some(target.incarnation))),
        vec![target.agent_id.clone(), peer.agent_id.clone()],
    );

    // Both target and peer hold active occupancies.
    let target_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-target".into(),
        execution_root_id: "shared-conflict-root".into(),
        workspace_id: "ws-shared".into(),
        holder_agent_id: target.agent_id.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: target.created_at + chrono::Duration::milliseconds(1),
        released_at: None,
    };
    let peer_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-peer".into(),
        execution_root_id: "shared-conflict-root".into(),
        workspace_id: "ws-shared".into(),
        holder_agent_id: peer.agent_id.clone(),
        access_mode: WorkspaceAccessMode::SharedRead,
        acquired_at: peer.created_at + chrono::Duration::milliseconds(1),
        released_at: None,
    };
    db.workspace_occupancies().upsert(&target_occ).unwrap();
    db.workspace_occupancies().upsert(&peer_occ).unwrap();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE execution_root_entries SET removed_at = ?1 WHERE execution_root_id = ?2",
            rusqlite::params![&now_ts, "shared-conflict-root"],
        )?;
        Ok(())
    })
    .unwrap();
    let raw_before = raw_root_row(db, "shared-conflict-root");

    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    assert!(host.execute_deletion_job(job.clone()).await.is_err());
    let parked = assert_parked_conflict_parity(
        &host,
        &target.agent_id,
        "shared-conflict-root",
        "removed_at_mismatch",
    );

    // Existing quarantine-worktree must NOT relax its checks to accept a conflicting row,
    // and force-delete must NOT bypass the parked #5574 job.
    let force_err = host
        .begin_force_delete_agent(
            &target.agent_id,
            crate::host::ForceDeleteSubmitOptions {
                expected_incarnation: target.incarnation,
                reason: "attempt bypass".into(),
                confirm: true,
                cascade_supervised_children: false,
                archive: true,
                confirmation_token: None,
                control_principal: "trusted_local_operator".into(),
                declared_caller_agent_id: None,
            },
        )
        .await
        .expect_err("force delete must not bypass a parked #5574 job");
    assert!(
        force_err
            .to_string()
            .contains("force_delete_existing_job_conflict"),
        "{force_err}"
    );

    let decision = AgentDeletionResolution::RetainConflictingRoot {
        incarnation: target.incarnation,
        deletion_id: parked.deletion_id.clone(),
        execution_root_id: "shared-conflict-root".into(),
    };
    let (_, resumed_1, _) = host
        .resolve_agent_deletion(&target.agent_id, decision.clone(), "trusted_local_operator")
        .await
        .unwrap();
    assert_eq!(resumed_1.status, AgentDeletionStatus::Pending);

    // Identical replay is idempotent.
    let (_, resumed_2, _) = host
        .resolve_agent_deletion(&target.agent_id, decision, "trusted_local_operator")
        .await
        .unwrap();
    assert_eq!(resumed_2.deletion_id, resumed_1.deletion_id);

    // Execute original job to completion.
    host.execute_deletion_job(resumed_1).await.unwrap();
    let (final_identity, final_job) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    let final_job = final_job.unwrap();
    assert_eq!(final_identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    assert!(final_job
        .workspace_conflict_resolution
        .as_ref()
        .and_then(|r| r.consumed_at)
        .is_some());

    // Ambiguous registration row must NOT be rewritten.
    assert_eq!(raw_root_row(db, "shared-conflict-root"), raw_before);

    // Stopped target occupancy was released (and purged with target private state),
    // while peer occupancy & admission stay lossless!
    let all_occ = db.workspace_occupancies().latest_all().unwrap();
    assert!(all_occ
        .iter()
        .find(|o| o.occupancy_id == "occ-target")
        .is_none_or(|o| o.released_at.is_some()));
    assert!(all_occ
        .iter()
        .find(|o| o.occupancy_id == "occ-peer")
        .unwrap()
        .released_at
        .is_none());
    db.transaction(|tx| {
        holon_storage::reclamation::ensure_root_admission_tx(tx, "shared-conflict-root")
    })
    .expect("other holder must remain unblocked after conflict isolation");

    // Blocking #3 verification: peer holder can still perform normal registration
    // metadata writes (upsert_execution_root_entry_tx) AND explicit removal on the
    // retained root even though deleted `target` remains in `authorized_agent_ids`!
    let mut peer_updated_root: ExecutionRootEntry =
        serde_json::from_str(&raw_before.1).expect("valid root payload");
    peer_updated_root.removed_at = None;
    peer_updated_root.worktree.as_mut().unwrap().branch = Some("peer-active-branch".into());
    db.execution_root_entries()
        .upsert(&peer_updated_root)
        .expect(
            "peer metadata update on retained root must not be blocked by deleted target fence",
        );

    // Conversely, trying to register a DIFFERENT root citing deleted `target` in
    // authorized_agent_ids MUST still be blocked by target's deletion fence.
    let mut unrelated_new_root = peer_updated_root.clone();
    unrelated_new_root.execution_root_id = "brand-new-fenced-root".into();
    unrelated_new_root.filesystem_path = PathBuf::from("/tmp/brand-new-fenced-wt");
    let fence_err = db
        .execution_root_entries()
        .upsert(&unrelated_new_root)
        .expect_err("exemption must be scoped strictly to the isolated retained root");
    assert!(
        fence_err.to_string().contains("agent_cleanup_fenced"),
        "{fence_err}"
    );

    // Explicit removal on the retained root by peer also succeeds cleanly.
    db.transaction(|tx| {
        tx.execute(
            "UPDATE execution_root_entries SET removed_at = NULL WHERE execution_root_id = 'shared-conflict-root'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(db
        .execution_root_entries()
        .mark_removed("shared-conflict-root")
        .unwrap());

    // Isolated resource is tracked as non-retryable retained.
    let resources = host
        .operator_deletion_resources(Some((&final_job.deletion_id, target.incarnation)))
        .unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].execution_root_id, "shared-conflict-root");
    assert_eq!(resources[0].status, "retained");
    assert_eq!(
        resources[0].reason.as_deref(),
        Some("registration_conflict_retained")
    );
    assert!(!resources[0].retryable);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_conflict_insufficient_evidence_rejects_and_revalidates_after_evidence_restored() {
    let (_home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "undecodable-recover");
    let db = host.runtime_db();
    let now_ts = Utc::now().to_rfc3339();
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO execution_root_entries
             (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
             VALUES ('corrupt-recover-root', 'ws-corrupt', '/tmp/corrupt-rec', 'git_worktree_root', ?1, ?1, '{not-valid-json')",
            [&now_ts],
        )?;
        Ok(())
    })
    .unwrap();

    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    assert!(host.execute_deletion_job(job.clone()).await.is_err());
    let parked = assert_parked_conflict_parity(
        &host,
        &target.agent_id,
        "corrupt-recover-root",
        "root_registration_undecodable",
    );

    // Insufficient evidence: undecodable payload MUST be rejected while keeping job parked.
    let decision = AgentDeletionResolution::RetainConflictingRoot {
        incarnation: target.incarnation,
        deletion_id: parked.deletion_id.clone(),
        execution_root_id: "corrupt-recover-root".into(),
    };
    let err = host
        .resolve_agent_deletion(&target.agent_id, decision.clone(), "trusted_local_operator")
        .await
        .expect_err("undecodable root cannot be safely separated");
    let msg = err.to_string();
    assert!(msg.contains("root_registration_undecodable"), "{msg}");
    assert!(msg.contains("read-only checks"), "{msg}");
    assert_eq!(
        host.operator_agent_deletion_status(&target.agent_id)
            .unwrap()
            .1
            .unwrap()
            .status,
        AgentDeletionStatus::NeedsAttention
    );

    // Restore decodable payload evidence (still has removed_at mismatch) and re-verify SAME job.
    seed_worktree_row(
        db,
        "corrupt-recover-root",
        "corrupt-recover-root",
        "ws-corrupt",
        Path::new("/tmp/corrupt-rec"),
        Some(&now_ts),
        None,
        Some((&target.agent_id, Some(target.incarnation))),
        vec![target.agent_id.clone()],
    );

    let (_, resumed, _) = host
        .resolve_agent_deletion(&target.agent_id, decision, "trusted_local_operator")
        .await
        .unwrap();
    assert_eq!(resumed.deletion_id, parked.deletion_id);
    assert_eq!(resumed.status, AgentDeletionStatus::Pending);
    host.execute_deletion_job(resumed).await.unwrap();
    assert_eq!(
        host.operator_agent_deletion_status(&target.agent_id)
            .unwrap()
            .1
            .unwrap()
            .status,
        AgentDeletionStatus::Completed
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_pre_upgrade_retrying_rejudges_and_preserves_registration_missing_and_transient_retry(
) {
    let (_home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "retrying-upgrade");
    let db = host.runtime_db();

    // Seed an occupancy whose execution_root_id genuinely does not exist in execution_root_entries.
    let occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-missing-root".into(),
        execution_root_id: "truly-missing-root".into(),
        workspace_id: "ws-missing".into(),
        holder_agent_id: target.agent_id.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: target.created_at + chrono::Duration::milliseconds(1),
        released_at: None,
    };
    db.workspace_occupancies().upsert(&occ).unwrap();

    // Also seed an unrelated anomalous row that would have caused retryable_failed pre-upgrade.
    let now_ts = Utc::now().to_rfc3339();
    seed_worktree_row(
        db,
        "unrelated-pre-upgrade",
        "unrelated-pre-upgrade",
        "ws-other",
        Path::new("/tmp/unrelated-pre"),
        Some(&now_ts),
        None,
        Some(("other-agent", Some(1))),
        vec!["other-agent".into()],
    );

    let (_, mut job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    // Simulate a pre-upgrade job stuck in retryable_failed at Workspace phase (after Quiesce settled).
    crate::runtime_db::agent_deletion_cleanup::settle_execution(
        db,
        &target.agent_id,
        target.incarnation,
        Utc::now(),
    )
    .unwrap();
    job.phase = AgentDeletionPhase::Workspace;
    job.status = AgentDeletionStatus::RetryableFailed;
    job.attempts = 12;
    job.last_error = Some("inconsistent root registration".into());
    job.next_attempt_at = Some(Utc::now() - chrono::Duration::seconds(1));
    db.agent_deletions().update(&job).unwrap();

    // On next attempt, it re-judges: unrelated anomaly is skipped, truly missing root gets `registration_missing`, and deletion completes!
    host.execute_deletion_job(job.clone()).await.unwrap();
    let final_job = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    let resources = host
        .operator_deletion_resources(Some((&final_job.deletion_id, target.incarnation)))
        .unwrap();
    assert!(
        resources
            .iter()
            .any(|r| r.execution_root_id == "truly-missing-root"
                && r.reason.as_deref() == Some("registration_missing")),
        "truly missing root must retain registration_missing contract: {resources:?}"
    );

    // Transient DB/IO errors must still classify as Retryable (never globally flipped).
    let transient = anyhow::anyhow!("database is locked");
    assert_eq!(
        crate::types::deletion_failure::classify_deletion_failure(&transient),
        crate::types::deletion_failure::DeletionFailureClass::Retryable
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_conflict_repark_invalidates_unconsumed_receipt_and_allows_recovery() {
    let (_home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "repark-receipt-target");
    let db = host.runtime_db();
    let now_ts = Utc::now().to_rfc3339();

    // Seed conflict root A and park the job on A.
    seed_worktree_row(
        db,
        "conflict-root-a",
        "conflict-root-a",
        "ws-repark",
        Path::new("/tmp/conflict-a"),
        Some(&now_ts),
        None,
        Some((&target.agent_id, Some(target.incarnation))),
        vec![target.agent_id.clone()],
    );
    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    assert!(host.execute_deletion_job(job.clone()).await.is_err());
    let parked_a = assert_parked_conflict_parity(
        &host,
        &target.agent_id,
        "conflict-root-a",
        "removed_at_mismatch",
    );

    // Approve retain-conflicting-root for A -> job returns to Pending with unconsumed receipt.
    let decision_a = AgentDeletionResolution::RetainConflictingRoot {
        incarnation: target.incarnation,
        deletion_id: parked_a.deletion_id.clone(),
        execution_root_id: "conflict-root-a".into(),
    };
    let (_, resumed_a, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            decision_a.clone(),
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(resumed_a.status, AgentDeletionStatus::Pending);

    // Before executing, a second associated conflict root B appears -> worker re-parks on B!
    seed_worktree_row(
        db,
        "conflict-root-b",
        "conflict-root-b",
        "ws-repark",
        Path::new("/tmp/conflict-b"),
        Some(&now_ts),
        None,
        Some((&target.agent_id, Some(target.incarnation))),
        vec![target.agent_id.clone()],
    );
    assert!(host.execute_deletion_job(resumed_a).await.is_err());
    let reparked_b = assert_parked_conflict_parity(
        &host,
        &target.agent_id,
        "conflict-root-b",
        "removed_at_mismatch",
    );
    // Unconsumed receipt for A MUST have been invalidated on re-park (Blocking #1).
    assert!(
        reparked_b
            .workspace_conflict_resolution
            .as_ref()
            .and_then(|r| r.invalidated_at)
            .is_some(),
        "re-parked job must invalidate unconsumed prior conflict receipt"
    );

    // Replaying A MUST NOT silently return a stuck NeedsAttention job; it must reject
    // because the active stop is now conflict-root-b.
    let replay_a_err = host
        .resolve_agent_deletion(&target.agent_id, decision_a, "trusted_local_operator")
        .await
        .expect_err("replaying stale root A after re-park on B must fail");
    assert!(
        replay_a_err.to_string().contains("conflict-root-b"),
        "{replay_a_err}"
    );

    // While BOTH A and B remain conflicting, retaining only B must fail cleanly (multi-conflict).
    let decision_b = AgentDeletionResolution::RetainConflictingRoot {
        incarnation: target.incarnation,
        deletion_id: reparked_b.deletion_id.clone(),
        execution_root_id: "conflict-root-b".into(),
    };
    assert!(
        host.resolve_agent_deletion(
            &target.agent_id,
            decision_b.clone(),
            "trusted_local_operator"
        )
        .await
        .is_err(),
        "cannot isolate only B while A is still an unresolved conflict"
    );

    // Fix A externally so ONLY B remains conflicting; then retain-conflicting-root
    // on B succeeds and completes the job cleanly!
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM execution_root_entries WHERE execution_root_id = 'conflict-root-a'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let (_, resumed_b, _) = host
        .resolve_agent_deletion(&target.agent_id, decision_b, "trusted_local_operator")
        .await
        .unwrap();
    assert_eq!(resumed_b.status, AgentDeletionStatus::Pending);
    host.execute_deletion_job(resumed_b).await.unwrap();
    assert_eq!(
        host.operator_agent_deletion_status(&target.agent_id)
            .unwrap()
            .1
            .unwrap()
            .status,
        AgentDeletionStatus::Completed
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_conflict_retain_rejects_non_conflict_park_healthy_root_and_bad_incarnation() {
    let (_home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "non-conflict-park-target");
    let db = host.runtime_db();
    let now_ts = Utc::now().to_rfc3339();

    // Seed both a healthy root and an anomalous root.
    seed_worktree_row(
        db,
        "healthy-root-1",
        "healthy-root-1",
        "ws-clean",
        Path::new("/tmp/healthy-root-1"),
        None,
        None,
        Some((&target.agent_id, Some(target.incarnation))),
        vec![target.agent_id.clone()],
    );
    seed_worktree_row(
        db,
        "bystander-conflict-root",
        "bystander-conflict-root",
        "ws-clean",
        Path::new("/tmp/bystander-conflict"),
        Some(&now_ts),
        None,
        Some((&target.agent_id, Some(target.incarnation))),
        vec![target.agent_id.clone()],
    );

    let (_, mut job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    crate::runtime_db::agent_deletion_cleanup::settle_execution(
        db,
        &target.agent_id,
        target.incarnation,
        Utc::now(),
    )
    .unwrap();
    // Simulate a non-conflict Workspace park (e.g. consume_workspace_resume failure):
    // NeedsAttention + TerminalInvariant + OwnershipResolution, but workspace_conflict = None!
    job.phase = AgentDeletionPhase::Workspace;
    job.park_for_attention(
        AgentDeletionFailureKind::TerminalInvariant,
        "resume-workspace evidence failed".into(),
        Utc::now(),
    );
    job.required_input = Some(AgentDeletionRequiredInput::OwnershipResolution);
    job.workspace_conflict = None;
    db.agent_deletions().update(&job).unwrap();

    // Blocking #2: retain-conflicting-root MUST NOT bypass a non-conflict Workspace park.
    let err = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: target.incarnation,
                deletion_id: job.deletion_id.clone(),
                execution_root_id: "bystander-conflict-root".into(),
            },
            "trusted_local_operator",
        )
        .await
        .expect_err("must reject retain-conflicting-root when workspace_conflict is absent");
    assert!(
        err.to_string()
            .contains("workspace_conflict diagnostic is absent"),
        "{err}"
    );

    // Also test mismatched incarnation & healthy root rejection when workspace_conflict is set.
    job.workspace_conflict = Some(crate::types::WorkspaceConflictDiagnostic {
        conflict_type: "removed_at_mismatch".into(),
        execution_root_id: Some("healthy-root-1".into()),
        payload_execution_root_id: None,
        next_step: "inspect".into(),
    });
    db.agent_deletions().update(&job).unwrap();

    let bad_inc_err = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: target.incarnation + 99,
                deletion_id: job.deletion_id.clone(),
                execution_root_id: "healthy-root-1".into(),
            },
            "trusted_local_operator",
        )
        .await
        .expect_err("must reject mismatched incarnation");
    assert!(
        bad_inc_err.to_string().contains("scope")
            || bad_inc_err.to_string().contains("incarnation"),
        "{bad_inc_err}"
    );

    let healthy_err = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: target.incarnation,
                deletion_id: job.deletion_id.clone(),
                execution_root_id: "healthy-root-1".into(),
            },
            "trusted_local_operator",
        )
        .await
        .expect_err("must reject healthy root");
    assert!(
        healthy_err.to_string().contains("cannot safely separate")
            || healthy_err
                .to_string()
                .contains("not an active registration conflict"),
        "{healthy_err}"
    );
    host.shutdown().await.unwrap();
}
