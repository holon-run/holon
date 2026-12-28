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

fn attach_workspace(db: &RuntimeDb, agent_id: &str, workspace_id: &str) {
    let mut state = db
        .agent_states()
        .latest(agent_id)
        .unwrap()
        .unwrap_or_else(|| crate::types::AgentState::new(agent_id.to_owned()));
    if !state.attached_workspaces.iter().any(|w| w == workspace_id) {
        state.attached_workspaces.push(workspace_id.to_owned());
        db.agent_states().upsert_for_fixture(&state).unwrap();
    }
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
    attach_workspace(db, &target.agent_id, "ws-stale");

    // Unattached unrelated stale tombstone must NOT be scanned or modified (#5843).
    seed_worktree_row(
        db,
        "unrelated-stale-tombstone-root",
        "unrelated-stale-tombstone-root",
        "ws-unrelated-stale",
        &home.path().join("missing-unrelated-stale"),
        Some(&stale_removed_at.to_rfc3339()),
        None,
        None,
        Vec::new(),
    );
    let unrelated_before = raw_root_row(db, "unrelated-stale-tombstone-root");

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
    assert_eq!(
        raw_root_row(db, "unrelated-stale-tombstone-root"),
        unrelated_before
    );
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
        attach_workspace(db, &target.agent_id, "ws-1");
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
        attach_workspace(db, &target.agent_id, "ws-1");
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
        attach_workspace(db, &target.agent_id, "ws-mystery");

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
        attach_workspace(db, &target.agent_id, "ws-corrupt");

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
    attach_workspace(db, &target.agent_id, "ws-shared");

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

    // Previewing force-delete on a parked #5574 job shows eligible in-place takeover
    // without mutating the parked job during dry-run preview; explicit non-force
    // `retain_conflicting_root` continues to resolve the original job directly.
    let takeover_preview = host
        .preview_force_delete_agent(&target.agent_id, Some(target.incarnation), false, true)
        .await
        .unwrap();
    assert!(
        takeover_preview.eligible,
        "force-delete preview must offer in-place rescue for parked #5574 job: {takeover_preview:?}"
    );
    assert_eq!(
        takeover_preview
            .existing_job
            .as_ref()
            .map(|j| j.deletion_id.as_str()),
        Some(parked.deletion_id.as_str())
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
    attach_workspace(db, &target.agent_id, "ws-corrupt");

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

    // Seed an active workspace binding whose execution_root_id genuinely does
    // not exist in execution_root_entries (under #5843, policy v2 derives missing
    // registrations from current bindings/tasks, not stale occupancies).
    let mut target_state = db.agent_states().latest(&target.agent_id).unwrap().unwrap();
    target_state.attached_workspaces.push("ws-missing".into());
    target_state.active_workspace_entry = Some(crate::types::ActiveWorkspaceEntry {
        workspace_id: "ws-missing".into(),
        workspace_anchor: PathBuf::from("/tmp/ws-missing"),
        execution_root_id: "truly-missing-root".into(),
        execution_root: PathBuf::from("/tmp/ws-missing-wt"),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: PathBuf::from("/tmp/ws-missing-wt"),
        occupancy_id: Some("occ-missing-root".into()),
        projection_metadata: None,
    });
    db.agent_states().upsert_for_fixture(&target_state).unwrap();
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
    attach_workspace(db, &target.agent_id, "ws-repark");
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

    // Sequential multi-root recovery (#5843): isolating B while A is also a
    // decodable registration conflict records B's receipt, keeps the job parked
    // in NeedsAttention (NOT Pending), and advances active `workspace_conflict`
    // to A so the operator can resolve A next without editing SQLite.
    let decision_b = AgentDeletionResolution::RetainConflictingRoot {
        incarnation: target.incarnation,
        deletion_id: reparked_b.deletion_id.clone(),
        execution_root_id: "conflict-root-b".into(),
    };
    let (_, stepped_b, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            decision_b.clone(),
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(stepped_b.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        stepped_b
            .workspace_conflict
            .as_ref()
            .and_then(|c| c.execution_root_id.as_deref()),
        Some("conflict-root-a")
    );

    // Replaying B while parked waiting for A is idempotent with zero duplicate audits.
    let (_, replayed_b, _) = host
        .resolve_agent_deletion(&target.agent_id, decision_b, "trusted_local_operator")
        .await
        .unwrap();
    assert_eq!(replayed_b.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        replayed_b
            .workspace_conflict
            .as_ref()
            .and_then(|c| c.execution_root_id.as_deref()),
        Some("conflict-root-a")
    );

    // Now retain A sequentially -> transitions to Pending and completes with
    // BOTH A and B preserved untouched in execution_root_entries!
    let decision_a_second = AgentDeletionResolution::RetainConflictingRoot {
        incarnation: target.incarnation,
        deletion_id: reparked_b.deletion_id.clone(),
        execution_root_id: "conflict-root-a".into(),
    };
    let (_, resumed_both, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            decision_a_second,
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(resumed_both.status, AgentDeletionStatus::Pending);
    host.execute_deletion_job(resumed_both).await.unwrap();
    let final_job = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    let resources = host
        .operator_deletion_resources(Some((&final_job.deletion_id, target.incarnation)))
        .unwrap();
    for root_id in ["conflict-root-a", "conflict-root-b"] {
        assert!(
            resources.iter().any(|r| {
                r.execution_root_id == root_id
                    && r.status == "retained"
                    && r.reason.as_deref() == Some("registration_conflict_retained")
                    && !r.retryable
            }),
            "expected {root_id} retained in deletion_resources: {resources:?}"
        );
    }
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_multi_canonical_root_removed_at_mismatch_sequential_recovery_and_409_dedup() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let target = retained_cleanup_fixture(&host, "multi-canonical-target");
    let peer = retained_cleanup_fixture(&host, "multi-canonical-peer");
    let now = Utc::now();
    let now_ts = now.to_rfc3339();

    // Seed TWO historical canonical_root rows both with `removed_at_mismatch`
    // (the exact holon-ops counterexample from #5843 comments), plus an
    // unrelated peer canonical root that must remain untouched.
    for (root_id, ws_id, path) in [
        ("canonical_root:ws-a", "ws-a", "/tmp/ws-a"),
        ("canonical_root:ws-b", "ws-b", "/tmp/ws-b"),
    ] {
        let entry = ExecutionRootEntry {
            execution_root_id: root_id.into(),
            workspace_id: ws_id.into(),
            filesystem_path: PathBuf::from(path),
            root_kind: WorkspaceProjectionKind::CanonicalRoot,
            created_at: now - chrono::Duration::seconds(30),
            removed_at: None,
            worktree: None,
        };
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO execution_root_entries
                 (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
                 VALUES (?1, ?2, ?3, 'canonical_root', ?4, ?5, ?6)",
                rusqlite::params![
                    root_id,
                    ws_id,
                    path,
                    entry.created_at.to_rfc3339(),
                    &now_ts,
                    serde_json::to_string(&entry)?,
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    // Attach both workspaces to target (simulating historical workspace bindings
    // whose workspace_entries were removed).
    db.transaction(|tx| {
        let mut state = db
            .agent_states()
            .latest(&target.agent_id)?
            .unwrap_or_else(|| crate::types::AgentState::new(target.agent_id.clone()));
        state.attached_workspaces = vec!["ws-a".into(), "ws-b".into()];
        crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)
    })
    .unwrap();

    // Seed a shared worktree with peer so we verify peer stays untouched.
    seed_worktree_row(
        db,
        "shared-wt-peer",
        "shared-wt-peer",
        "ws-shared",
        Path::new("/tmp/shared-wt-peer"),
        None,
        None,
        Some((&peer.agent_id, Some(peer.incarnation))),
        vec![peer.agent_id.clone(), target.agent_id.clone()],
    );

    let before_a = raw_root_row(db, "canonical_root:ws-a");
    let before_b = raw_root_row(db, "canonical_root:ws-b");

    // Safe cleanup on target -> parks in NeedsAttention / Workspace / OwnershipResolution on root A.
    let (_, job, _, _) = host
        .begin_control_plane_agent_cleanup(
            &target.agent_id,
            target.incarnation,
            "authenticated_operator_control",
            None,
        )
        .await
        .unwrap();
    assert!(host.execute_deletion_job(job.clone()).await.is_err());

    let (_, parked) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    let parked = parked.unwrap();
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked.phase, AgentDeletionPhase::Workspace);
    assert_eq!(
        parked
            .workspace_conflict
            .as_ref()
            .and_then(|c| c.execution_root_id.as_deref()),
        Some("canonical_root:ws-a")
    );

    // Inject BOTH:
    // - an UNATTACHED unrelated corrupt root (`ws-unrelated-bad`) which MUST NOT
    //   block target deletion (#5843), AND
    // - a SCOPED unresolvable (undecodable) root inside attached `ws-a` to verify:
    //   (1) retain-conflicting-root on A fails closed (409) with zero side effects,
    //   (2) error message is NOT duplicated 3x, and does not advise blindly retrying A.
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO execution_root_entries
             (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
             VALUES ('unrelated-bad-root', 'ws-unrelated-bad', '/tmp/ws-unrelated-bad', 'git_worktree_root', ?1, NULL, '{broken-unrelated')",
            rusqlite::params![&now_ts],
        )?;
        tx.execute(
            "INSERT INTO execution_root_entries
             (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
             VALUES ('bad-undecodable-root', 'ws-a', '/tmp/ws-a-bad', 'git_worktree_root', ?1, NULL, '{broken-json')",
            rusqlite::params![&now_ts],
        )?;
        Ok(())
    })
    .unwrap();
    let unresolvable_err = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: target.incarnation,
                deletion_id: parked.deletion_id.clone(),
                execution_root_id: "canonical_root:ws-a".into(),
            },
            "trusted_local_operator",
        )
        .await
        .expect_err("must reject when undecodable evidence remains");
    let err_text = unresolvable_err.to_string();
    assert!(
        err_text.contains("bad-undecodable-root") && err_text.contains("undecodable"),
        "{err_text}"
    );
    assert_eq!(
        err_text.matches("cannot safely separate root").count(),
        1,
        "409 error text must not repeat the same wrapper multiple times: {err_text}"
    );
    // Zero side effects while blocked.
    let (_, still_parked) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    let still_parked = still_parked.unwrap();
    assert_eq!(still_parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(still_parked.updated_at, parked.updated_at);
    assert!(still_parked.workspace_conflict_resolution.is_none());

    // Remove the undecodable row so ONLY the two `removed_at_mismatch` canonical roots remain.
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM execution_root_entries WHERE execution_root_id = 'bad-undecodable-root'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    // Calling B out of order while active conflict is A still rejects cleanly (non-duplicated).
    let wrong_order_err = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: target.incarnation,
                deletion_id: parked.deletion_id.clone(),
                execution_root_id: "canonical_root:ws-b".into(),
            },
            "trusted_local_operator",
        )
        .await
        .expect_err("out-of-order root B must reject while active conflict is A");
    assert_eq!(
        wrong_order_err
            .to_string()
            .matches("does not match the active workspace conflict root")
            .count(),
        1
    );

    // Step 1: retain-conflicting-root on A -> keeps job NeedsAttention and advances active conflict to B!
    let (_, after_a, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: target.incarnation,
                deletion_id: parked.deletion_id.clone(),
                execution_root_id: "canonical_root:ws-a".into(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(after_a.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        after_a
            .workspace_conflict
            .as_ref()
            .and_then(|c| c.execution_root_id.as_deref()),
        Some("canonical_root:ws-b")
    );

    // Step 2: retain-conflicting-root on B -> transitions original job to Pending!
    let (_, after_b, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: target.incarnation,
                deletion_id: parked.deletion_id.clone(),
                execution_root_id: "canonical_root:ws-b".into(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(after_b.status, AgentDeletionStatus::Pending);
    assert!(after_b.workspace_conflict.is_none());

    // Execute original job -> completes identity deletion while unrelated bad
    // root (`ws-unrelated-bad`) does NOT block, historical `authorized_agent_ids`
    // in unattached `ws-shared` stays untouched without blocking peer (#5843),
    // and both canonical_root rows remain untouched!
    host.execute_deletion_job(after_b).await.unwrap();
    let (final_id, final_job) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    let final_job = final_job.unwrap();
    assert_eq!(final_job.deletion_id, parked.deletion_id);
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);

    assert_eq!(raw_root_row(db, "canonical_root:ws-a"), before_a);
    assert_eq!(raw_root_row(db, "canonical_root:ws-b"), before_b);
    let shared_after = db
        .execution_root_entries()
        .get("shared-wt-peer")
        .unwrap()
        .unwrap();
    let shared_auth = &shared_after.worktree.unwrap().authorized_agent_ids;
    assert!(shared_auth.contains(&peer.agent_id));
    // Unattached historical `authorized_agent_ids` entry is allowed to remain
    // without blocking peer admission (#5843 ruling).
    db.transaction(|tx| holon_storage::reclamation::ensure_root_admission_tx(tx, "shared-wt-peer"))
        .expect(
            "peer root with historical target list entry must remain usable after target deletion",
        );

    let resources = host
        .operator_deletion_resources(Some((&final_job.deletion_id, target.incarnation)))
        .unwrap();
    for root_id in ["canonical_root:ws-a", "canonical_root:ws-b"] {
        assert!(
            resources.iter().any(|r| {
                r.execution_root_id == root_id
                    && r.status == "retained"
                    && r.reason.as_deref() == Some("registration_conflict_retained")
            }),
            "missing retained resource for {root_id}: {resources:?}"
        );
    }

    // Handoff audit emitted exactly once with isolated_conflict_count == 2.
    let handoff_audits: Vec<_> = db
        .audit_events()
        .recent(None, 200)
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == "agent_deletion_workspace_handed_off"
                && e.data["deletion_id"].as_str() == Some(final_job.deletion_id.as_str())
        })
        .collect();
    assert_eq!(handoff_audits.len(), 1);
    assert_eq!(handoff_audits[0].data["isolated_conflict_count"], 2);

    // And verify `--force` on a second agent attached to the same two conflicting
    // canonical roots auto-isolates both roots in one pass without parking.
    let force_target = retained_cleanup_fixture(&host, "multi-canonical-force-target");
    db.transaction(|tx| {
        let mut state = db
            .agent_states()
            .latest(&force_target.agent_id)?
            .unwrap_or_else(|| crate::types::AgentState::new(force_target.agent_id.clone()));
        state.attached_workspaces = vec!["ws-a".into(), "ws-b".into()];
        crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)
    })
    .unwrap();
    let force_preview = host
        .preview_force_delete_agent(
            &force_target.agent_id,
            Some(force_target.incarnation),
            false,
            false,
        )
        .await
        .unwrap();
    assert!(force_preview.eligible, "{force_preview:?}");
    let (_, force_job, _) = host
        .begin_force_delete_agent(
            &force_target.agent_id,
            crate::host::ForceDeleteSubmitOptions {
                expected_incarnation: force_target.incarnation,
                reason: "auto-isolate-multi-root-conflicts".into(),
                confirm: true,
                cascade_supervised_children: false,
                archive: false,
                confirmation_token: force_preview.confirmation_token,
                control_principal: "operator".into(),
                declared_caller_agent_id: None,
            },
        )
        .await
        .unwrap();
    host.execute_deletion_job(force_job.clone()).await.unwrap();
    let (force_final_id, force_final_job) = host
        .operator_agent_deletion_status(&force_target.agent_id)
        .unwrap();
    assert_eq!(force_final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(
        force_final_job.unwrap().status,
        AgentDeletionStatus::Completed
    );
    let force_resources = host
        .operator_deletion_resources(Some((&force_job.deletion_id, force_target.incarnation)))
        .unwrap();
    assert_eq!(force_resources.len(), 2);
    assert_eq!(raw_root_row(db, "canonical_root:ws-a"), before_a);
    assert_eq!(raw_root_row(db, "canonical_root:ws-b"), before_b);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_and_repair_fail_closed_on_5836_stopped_schedule_with_exit_unknown() {
    use crate::runtime::workspace::{WorkspaceExecutionObservation, WorkspaceExecutionState};
    use crate::system::WorkspaceUsageIntent;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let target = retained_cleanup_fixture(&host, "stop-exit-unknown-target");
    let peer = retained_cleanup_fixture(&host, "stop-exit-unknown-peer");
    let bystander = retained_cleanup_fixture(&host, "stop-exit-unknown-bystander");

    // Seed shared worktree with target + peer, and attach `ws-exit-unknown` to target
    // so target holds an active workspace grant before deletion.
    seed_worktree_row(
        db,
        "wt-exit-unknown",
        "wt-exit-unknown",
        "ws-exit-unknown",
        Path::new("/tmp/wt-exit-unknown"),
        None,
        None,
        Some((&peer.agent_id, Some(peer.incarnation))),
        vec![peer.agent_id.clone(), target.agent_id.clone()],
    );
    attach_workspace(db, &target.agent_id, "ws-exit-unknown");

    // Park a bystander deletion job to confirm single-job recovery never bulk-resumes others.
    let (_, mut bystander_job, _) = host
        .begin_public_agent_deletion(&bystander.agent_id, false, "operator")
        .await
        .unwrap();
    bystander_job.phase = AgentDeletionPhase::Workspace;
    bystander_job.park_for_attention(
        AgentDeletionFailureKind::TerminalInvariant,
        "bystander parked".into(),
        Utc::now(),
    );
    db.agent_deletions().update(&bystander_job).unwrap();

    // Simulate #5836 Stop: scheduling stopped, active_workspace_entry cleared, runtime unloaded,
    // BUT a live ExitUnknown execution observation persists in HostRegistry!
    host.inner
        .registry
        .register_live_execution_observation(WorkspaceExecutionObservation {
            execution_id: "exec-stop-unknown-1".into(),
            holder_agent_id: target.agent_id.clone(),
            holder_incarnation: Some(target.incarnation),
            workspace_id: Some("ws-exit-unknown".into()),
            execution_root_id: Some("wt-exit-unknown".into()),
            root_generation: None,
            execution_root_path: Some(PathBuf::from("/tmp/wt-exit-unknown")),
            intent: Some(WorkspaceUsageIntent::Write),
            state: WorkspaceExecutionState::ExitUnknown,
        });

    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    let deletion_id = job.deletion_id.clone();

    // Executing the deletion job MUST park in NeedsAttention / Workspace on execution_exit_unknown
    // with zero revocation of peer or target and zero handoff side effects.
    assert!(host.execute_deletion_job(job).await.is_err());
    let parked = assert_parked_conflict_parity(
        &host,
        &target.agent_id,
        "wt-exit-unknown",
        "execution_exit_unknown",
    );
    assert!(
        parked
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("execution_exit_proof:exec-stop-unknown-1")),
        "missing evidence must name the unconfirmed execution: {:?}",
        parked.last_error
    );
    assert!(db.deletion_resource_counts(&deletion_id).unwrap().is_none());
    let shared_while_blocked = db
        .execution_root_entries()
        .get("wt-exit-unknown")
        .unwrap()
        .unwrap();
    let auth_while_blocked = &shared_while_blocked.worktree.unwrap().authorized_agent_ids;
    assert!(auth_while_blocked.contains(&peer.agent_id));
    assert!(auth_while_blocked.contains(&target.agent_id));

    // Read-only single-job inspection via agent_deletion_repair surfaces execution_exit_unknown!
    let repair_inspect = host
        .inspect_deletion_repair(&target.agent_id)
        .await
        .unwrap();
    assert!(!repair_inspect.diagnostic.safe_to_repair);
    assert!(
        repair_inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "execution_exit_unknown"),
        "{:?}",
        repair_inspect.diagnostic.blockers
    );
    assert!(
        repair_inspect
            .diagnostic
            .missing_evidence
            .iter()
            .any(|m| m == "execution_exit_proof:exec-stop-unknown-1"),
        "{:?}",
        repair_inspect.diagnostic.missing_evidence
    );

    // Explicit reverify-workspace MUST reject while ExitUnknown persists (non-duplicated 409).
    let blocked_reverify = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: target.incarnation,
                deletion_id: deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .expect_err("reverify_workspace must reject while ExitUnknown persists");
    assert_eq!(
        blocked_reverify
            .to_string()
            .matches("execution exit unknown")
            .count(),
        1,
        "{blocked_reverify}"
    );

    // Confirm exit -> clear ExitUnknown observation -> explicit single-job reverify-workspace
    // resumes ONLY this original job (preserving attempts) and completes deletion cleanly!
    host.inner
        .registry
        .clear_live_execution_observation("exec-stop-unknown-1");
    let (_, resumed, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: target.incarnation,
                deletion_id: deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(resumed.status, AgentDeletionStatus::Pending);
    assert_eq!(resumed.phase, AgentDeletionPhase::Workspace);
    assert_eq!(resumed.attempts, parked.attempts);

    // Idempotent replay of reverify_workspace returns the same job without duplicating audits.
    let (_, replayed, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: target.incarnation,
                deletion_id: deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(replayed.deletion_id, deletion_id);

    host.execute_deletion_job(resumed).await.unwrap();
    let (final_id, final_job) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);

    // Target's effective workspace grant is revoked (and private state purged)
    // while peer's registration stays intact and usable without blocking peer (#5843).
    assert!(
        db.agent_states()
            .latest(&target.agent_id)
            .unwrap()
            .is_none_or(|s| s.attached_workspaces.is_empty()),
        "target effective workspace grants must be revoked"
    );
    let shared_after = db
        .execution_root_entries()
        .get("wt-exit-unknown")
        .unwrap()
        .unwrap();
    let auth_after = &shared_after.worktree.unwrap().authorized_agent_ids;
    assert!(auth_after.contains(&peer.agent_id));
    db.transaction(|tx| {
        holon_storage::reclamation::ensure_root_admission_tx(tx, "wt-exit-unknown")
    })
    .expect("peer root must remain usable after target deletion");

    // Bystander parked job remains untouched (no bulk recovery).
    let (_, bystander_after) = host
        .operator_agent_deletion_status(&bystander.agent_id)
        .unwrap();
    assert_eq!(
        bystander_after.unwrap().status,
        AgentDeletionStatus::NeedsAttention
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

#[tokio::test]
async fn handoff_5843_historical_authorized_list_only_keeps_peer_unblocked_and_allows_reincarnation_voluntary_selection(
) {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let target = retained_cleanup_fixture(&host, "hist-list-5843-target");
    let peer = retained_cleanup_fixture(&host, "hist-list-5843-peer");

    // Seed a peer-owned worktree in `ws-hist-list` where `target` ONLY appears
    // in historical `authorized_agent_ids` and has NO current `attached_workspaces` grant.
    let wt_path = PathBuf::from("/tmp/hist-list-5843-wt");
    seed_worktree_row(
        db,
        "wt-hist-list-only",
        "wt-hist-list-only",
        "ws-hist-list",
        &wt_path,
        None,
        None,
        Some((&peer.agent_id, Some(peer.incarnation))),
        vec![peer.agent_id.clone(), target.agent_id.clone()],
    );
    let raw_before = raw_root_row(db, "wt-hist-list-only");

    // Verify `effective_access_for_active_entry` does NOT grant access from historical list alone.
    let probe_entry = crate::types::ActiveWorkspaceEntry {
        workspace_id: "ws-hist-list".into(),
        workspace_anchor: PathBuf::from("/tmp/ws-hist-list"),
        execution_root_id: "wt-hist-list-only".into(),
        execution_root: wt_path.clone(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: wt_path.clone(),
        occupancy_id: None,
        projection_metadata: None,
    };
    let target_state_before = db.agent_states().latest(&target.agent_id).unwrap().unwrap();
    assert_eq!(
        crate::runtime::workspace::effective_access_for_active_entry(
            &target.agent_id,
            &target_state_before.attached_workspaces,
            Some(&probe_entry),
            Some(crate::system::WorkspaceUsageIntent::Write),
        ),
        crate::system::WorkspaceEffectiveAccess::Unauthorized
    );

    // Delete target: succeeds cleanly without scanning/rewriting `wt-hist-list-only`
    // and without creating any `deletion_resources` row for the peer-owned root.
    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job.clone()).await.unwrap();
    let (final_id, final_job) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);
    assert_eq!(
        raw_root_row(db, "wt-hist-list-only"),
        raw_before,
        "historical list entry in unattached workspace stays untouched without global purge"
    );
    assert!(
        host.operator_deletion_resources(Some((&job.deletion_id, target.incarnation)))
            .unwrap()
            .is_empty(),
        "historical authorized_agent_ids alone must not associate resources or schedule disposal"
    );

    // Shared peer remains completely unblocked: admission check AND root metadata updates succeed!
    db.transaction(|tx| {
        holon_storage::reclamation::ensure_root_admission_tx(tx, "wt-hist-list-only")
    })
    .expect("historical list entry for completed-deleted agent must not block peer admission");
    let mut peer_updated = db
        .execution_root_entries()
        .get("wt-hist-list-only")
        .unwrap()
        .unwrap();
    peer_updated.worktree.as_mut().unwrap().branch = Some("peer-continues-5843".into());
    db.execution_root_entries()
        .upsert(&peer_updated)
        .expect("peer update on existing root with historical list entry must succeed");

    // Brand-new root citing the deleted agent in `authorized_agent_ids` MUST still be fenced!
    let mut new_fenced = peer_updated.clone();
    new_fenced.execution_root_id = "wt-new-fenced-5843".into();
    new_fenced.filesystem_path = PathBuf::from("/tmp/wt-new-fenced-5843");
    let new_err = db
        .execution_root_entries()
        .upsert(&new_fenced)
        .expect_err("brand-new root citing deleted agent must remain fenced");
    assert!(
        new_err.to_string().contains("agent_cleanup_fenced"),
        "{new_err}"
    );

    // Recreate same-ID agent (incarnation 2):
    // - Without current workspace permission: cannot access `wt-hist-list-only` and inherits zero old bindings/tasks/executions.
    // - With explicit current workspace permission (`attached_workspaces`): CAN voluntarily select
    //   the existing worktree under current access/execution policy without becoming its registrar.
    let recreated = host
        .create_public_named_agent(&target.agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.incarnation, target.incarnation + 1);
    let inc2_state = db.agent_states().latest(&target.agent_id).unwrap().unwrap();
    assert!(
        !inc2_state
            .attached_workspaces
            .iter()
            .any(|w| w == "ws-hist-list"),
        "recreated incarnation must not inherit historical list workspace: {:?}",
        inc2_state.attached_workspaces
    );
    assert!(
        inc2_state.active_workspace_entry.as_ref().is_none_or(
            |e| e.workspace_id != "ws-hist-list" && e.execution_root_id != "wt-hist-list-only"
        ),
        "recreated incarnation must not inherit old active worktree binding: {:?}",
        inc2_state.active_workspace_entry
    );
    assert!(inc2_state.worktree_session.is_none());
    assert_eq!(
        crate::runtime::workspace::effective_access_for_active_entry(
            &target.agent_id,
            &inc2_state.attached_workspaces,
            Some(&probe_entry),
            Some(crate::system::WorkspaceUsageIntent::Write),
        ),
        crate::system::WorkspaceEffectiveAccess::Unauthorized
    );
    // Grant explicit current workspace permission to incarnation 2 (read-only mode stays read-only):
    let mut ro_probe = probe_entry.clone();
    ro_probe.access_mode = WorkspaceAccessMode::SharedRead;
    let inc2_attached = vec!["ws-hist-list".to_owned()];
    assert_eq!(
        crate::runtime::workspace::effective_access_for_active_entry(
            &target.agent_id,
            &inc2_attached,
            Some(&ro_probe),
            Some(crate::system::WorkspaceUsageIntent::Write),
        ),
        crate::system::WorkspaceEffectiveAccess::ReadOnly
    );
    // Registrar remains `peer` (incarnation 1), never inherited by recreated `target` (incarnation 2).
    let saved = db
        .execution_root_entries()
        .get("wt-hist-list-only")
        .unwrap()
        .unwrap();
    let tree = saved.worktree.unwrap();
    assert_eq!(
        tree.registered_by_agent_id.as_deref(),
        Some(peer.agent_id.as_str())
    );
    assert_eq!(tree.registered_by_incarnation, Some(peer.incarnation));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_5843_unselected_grant_separate_registrar_incarnation_and_bad_json_fail_closed() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let peer = retained_cleanup_fixture(&host, "unselected-peer-5843");
    let mut target = retained_cleanup_fixture(&host, "unselected-target-5843");
    target.incarnation = 2;
    db.transaction(|tx| crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &target))
        .unwrap();
    host.cache_agent_identity(&target).unwrap();

    // Target has an effective unselected workspace grant (`attached_workspaces` = ["ws-unselected"],
    // `active_workspace_entry` = None).
    attach_workspace(db, &target.agent_id, "ws-unselected");

    // 1. Current-incarnation owned worktree -> handed off (missing generation -> retained ownership_unproven or pending).
    seed_worktree_row(
        db,
        "wt-owned-inc2",
        "wt-owned-inc2",
        "ws-unselected",
        Path::new("/tmp/wt-owned-inc2"),
        None,
        None,
        Some((&target.agent_id, Some(2))),
        vec![target.agent_id.clone()],
    );
    // 2. Legacy registrar without incarnation -> retained `ownership_unproven` (`missing_registrar_incarnation`),
    //    NEVER claimed by name alone!
    seed_worktree_row(
        db,
        "wt-legacy-no-inc",
        "wt-legacy-no-inc",
        "ws-unselected",
        Path::new("/tmp/wt-legacy-no-inc"),
        None,
        None,
        Some((&target.agent_id, None)),
        vec![target.agent_id.clone()],
    );
    // 3. Prior-incarnation worktree (`incarnation = 1`) -> NOT claimed by incarnation 2!
    seed_worktree_row(
        db,
        "wt-prior-inc1",
        "wt-prior-inc1",
        "ws-unselected",
        Path::new("/tmp/wt-prior-inc1"),
        None,
        None,
        Some((&target.agent_id, Some(1))),
        vec![target.agent_id.clone()],
    );
    // 4. Peer-owned root with historical target in `authorized_agent_ids` -> NOT associated!
    seed_worktree_row(
        db,
        "wt-peer-list-in-ws",
        "wt-peer-list-in-ws",
        "ws-unselected",
        Path::new("/tmp/wt-peer-list-in-ws"),
        None,
        None,
        Some((&peer.agent_id, Some(peer.incarnation))),
        vec![peer.agent_id.clone(), target.agent_id.clone()],
    );

    let (_, job, _) = host
        .begin_public_agent_deletion(&target.agent_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job.clone()).await.unwrap();

    let (final_id, final_job) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);

    // Wait briefly for post-completion settlement of the 2 associated roots.
    let resources = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let rows = host
                .operator_deletion_resources(Some((&job.deletion_id, target.incarnation)))
                .unwrap();
            if rows.len() == 2
                && rows
                    .iter()
                    .all(|r| !matches!(r.status.as_str(), "pending" | "checking"))
            {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let by_root: std::collections::BTreeMap<&str, &holon_client::wire::DeletionResource> =
        resources
            .iter()
            .map(|r| (r.execution_root_id.as_str(), r))
            .collect();
    assert!(by_root.contains_key("wt-owned-inc2"));
    assert_eq!(by_root["wt-legacy-no-inc"].status, "retained");
    assert_eq!(
        by_root["wt-legacy-no-inc"].reason.as_deref(),
        Some("ownership_unproven")
    );
    assert_eq!(
        by_root["wt-legacy-no-inc"].evidence_basis.as_deref(),
        Some("missing_registrar_incarnation")
    );
    assert!(!by_root["wt-legacy-no-inc"].retryable);
    assert!(
        !by_root.contains_key("wt-prior-inc1"),
        "incarnation 2 must not claim incarnation 1's registration"
    );
    assert!(
        !by_root.contains_key("wt-peer-list-in-ws"),
        "historical authorized_agent_ids must not associate peer-owned root"
    );

    // Bad JSON in target `agent_states` MUST fail closed (never substitute for revocation proof!).
    let corrupt_state_agent = retained_cleanup_fixture(&host, "corrupt-state-5843");
    let (_, bad_state_job, _) = host
        .begin_public_agent_deletion(&corrupt_state_agent.agent_id, false, "operator")
        .await
        .unwrap();
    crate::runtime_db::agent_deletion_cleanup::settle_execution(
        db,
        &corrupt_state_agent.agent_id,
        corrupt_state_agent.incarnation,
        Utc::now(),
    )
    .unwrap();
    let mut bad_state_job = bad_state_job;
    bad_state_job.phase = AgentDeletionPhase::Workspace;
    db.agent_deletions().update(&bad_state_job).unwrap();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_states SET payload_json = '{corrupt-agent-state' WHERE agent_id = ?1",
            [&corrupt_state_agent.agent_id],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(host.execute_deletion_job(bad_state_job).await.is_err());
    let (_, parked_state) = host
        .operator_agent_deletion_status(&corrupt_state_agent.agent_id)
        .unwrap();
    let parked_state = parked_state.unwrap();
    assert_eq!(parked_state.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        parked_state
            .workspace_conflict
            .as_ref()
            .map(|c| c.conflict_type.as_str()),
        Some("agent_state_undecodable")
    );

    // Bad JSON in target-owned `tasks` row MUST fail closed too!
    let corrupt_task_agent = retained_cleanup_fixture(&host, "corrupt-task-5843");
    let (_, mut bad_task_job, _) = host
        .begin_public_agent_deletion(&corrupt_task_agent.agent_id, false, "operator")
        .await
        .unwrap();
    crate::runtime_db::agent_deletion_cleanup::settle_execution(
        db,
        &corrupt_task_agent.agent_id,
        corrupt_task_agent.incarnation,
        Utc::now(),
    )
    .unwrap();
    bad_task_job.phase = AgentDeletionPhase::Workspace;
    db.agent_deletions().update(&bad_task_job).unwrap();
    let now_s = Utc::now().to_rfc3339();
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO tasks
             (task_id, owner_agent_id, identity_incarnation, task_publication_revision, kind, status, revision, created_at, updated_at, payload_json)
             VALUES ('task-corrupt-5843', ?1, ?2, 1, 'child_agent', 'completed', 0, ?3, ?3, '{corrupt-task')",
            rusqlite::params![corrupt_task_agent.agent_id, corrupt_task_agent.incarnation, now_s],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(host.execute_deletion_job(bad_task_job).await.is_err());
    let (_, parked_task) = host
        .operator_agent_deletion_status(&corrupt_task_agent.agent_id)
        .unwrap();
    let parked_task = parked_task.unwrap();
    assert_eq!(parked_task.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        parked_task
            .workspace_conflict
            .as_ref()
            .map(|c| c.conflict_type.as_str()),
        Some("task_evidence_undecodable")
    );

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_5843_explain_query_plan_and_unrelated_history_read_volume_invariance() {
    let measure_for_unrelated_count = |unrelated_n: usize| async move {
        let (_home, host) = test_host();
        let db = host.runtime_db();
        let target = retained_cleanup_fixture(&host, "target-eqp-5843");
        let now_s = Utc::now().to_rfc3339();

        // Seed target's own workspace + root so queries actually hit target data.
        attach_workspace(db, &target.agent_id, "ws-target-eqp");
        seed_worktree_row(
            db,
            "wt-target-eqp",
            "wt-target-eqp",
            "ws-target-eqp",
            Path::new("/tmp/wt-target-eqp"),
            None,
            None,
            Some((&target.agent_id, Some(target.incarnation))),
            vec![target.agent_id.clone()],
        );

        // Seed `unrelated_n` malformed/conflicting historical roots AND occupancies
        // for unrelated workspaces/agents (corrupt JSON, removed_at mismatch, id mismatch).
        db.transaction(|tx| {
            for i in 0..unrelated_n {
                let payload = if i % 3 == 0 {
                    "{corrupt-unrelated-json".to_owned()
                } else {
                    let entry = ExecutionRootEntry {
                        execution_root_id: if i % 3 == 1 {
                            format!("wrong-payload-id-{i}")
                        } else {
                            format!("unrelated-root-{i}")
                        },
                        workspace_id: format!("ws-unrelated-{i}"),
                        filesystem_path: PathBuf::from(format!("/tmp/unrelated-{i}")),
                        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                        created_at: Utc::now(),
                        removed_at: None,
                        worktree: None,
                    };
                    serde_json::to_string(&entry)?
                };
                let col_removed = (i % 3 == 2).then_some(now_s.as_str());
                tx.execute(
                    "INSERT INTO execution_root_entries
                     (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
                     VALUES (?1, ?2, ?3, 'git_worktree_root', ?4, ?5, ?6)",
                    rusqlite::params![
                        format!("unrelated-root-{i}"),
                        format!("ws-unrelated-{i}"),
                        format!("/tmp/unrelated-{i}"),
                        now_s,
                        col_removed,
                        payload,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO workspace_occupancies
                     (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
                     VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, ?6, '{corrupt-occ')",
                    rusqlite::params![
                        format!("unrelated-occ-{i}"),
                        format!("unrelated-root-{i}"),
                        format!("ws-unrelated-{i}"),
                        format!("unrelated-agent-{i}"),
                        now_s,
                        (i % 2 == 0).then_some(now_s.as_str()),
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();

        // 1. Assert EXPLAIN QUERY PLAN for EVERY handoff query uses SEARCH/INDEX
        //    and NEVER performs `SCAN execution_root_entries`, `SCAN workspace_occupancies`,
        //    `SCAN tasks`, or `SCAN agent_states`. Uses the exact SQL constants
        //    shared with `handoff.rs` so query drift is caught automatically.
        use crate::runtime_db::agent_deletion_cleanup::handoff::{
            HANDOFF_SQL_AGENT_STATE_BY_PK, HANDOFF_SQL_CHILD_TASKS_BY_CHILD,
            HANDOFF_SQL_OWNED_TASKS_BY_OWNER, HANDOFF_SQL_ROOTS_BY_PK_SET,
            HANDOFF_SQL_ROOTS_BY_WORKSPACE_SET,
        };
        let queries: [(&str, &str, Vec<&str>); 5] = [
            (
                "agent_states_pk",
                HANDOFF_SQL_AGENT_STATE_BY_PK,
                vec![target.agent_id.as_str()],
            ),
            (
                "tasks_owner_idx",
                HANDOFF_SQL_OWNED_TASKS_BY_OWNER,
                vec![target.agent_id.as_str()],
            ),
            (
                "tasks_child_idx",
                HANDOFF_SQL_CHILD_TASKS_BY_CHILD,
                vec![target.agent_id.as_str()],
            ),
            (
                "roots_pk",
                HANDOFF_SQL_ROOTS_BY_PK_SET,
                vec![r#"["wt-target-eqp"]"#],
            ),
            (
                "roots_workspace_idx",
                HANDOFF_SQL_ROOTS_BY_WORKSPACE_SET,
                vec![r#"["ws-target-eqp"]"#],
            ),
        ];

        let mut vm_steps = std::collections::BTreeMap::new();
        db.with_read(|conn| {
            for (label, sql, bind) in &queries {
                let mut eqp_stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                let details: Vec<String> = eqp_stmt
                    .query_map(rusqlite::params_from_iter(bind.iter()), |r| {
                        r.get::<_, String>(3)
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let joined = details.join(" | ");
                for forbidden in [
                    "SCAN execution_root_entries",
                    "SCAN workspace_occupancies",
                    "SCAN tasks",
                    "SCAN agent_states",
                ] {
                    assert!(
                        !joined.contains(forbidden),
                        "{label}: unexpected full table scan ({forbidden}) in EQP: {joined}"
                    );
                }
                assert!(
                    joined.contains("SEARCH"),
                    "{label}: expected indexed SEARCH in EQP: {joined}"
                );

                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(bind.iter()))?;
                let mut row_count = 0usize;
                while rows.next()?.is_some() {
                    row_count += 1;
                }
                drop(rows);
                let fullscan = stmt.get_status(rusqlite::StatementStatus::FullscanStep);
                let steps = stmt.get_status(rusqlite::StatementStatus::VmStep);
                assert_eq!(
                    fullscan, 0,
                    "{label}: expected 0 fullscan steps, got {fullscan}"
                );
                vm_steps.insert((*label).to_owned(), (row_count, steps));
            }
            Ok(())
        })
        .unwrap();

        // 2. Run actual end-to-end deletion job — unrelated malformed history must NOT block!
        let (_, job, _) = host
            .begin_public_agent_deletion(&target.agent_id, false, "operator")
            .await
            .unwrap();
        host.execute_deletion_job(job).await.unwrap();
        let (final_id, final_job) = host
            .operator_agent_deletion_status(&target.agent_id)
            .unwrap();
        assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
        assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);
        host.shutdown().await.unwrap();
        vm_steps
    };

    let small = measure_for_unrelated_count(10).await;
    let large = measure_for_unrelated_count(500).await;
    // Exact O(1) read-volume invariance across 50x unrelated history growth!
    assert_eq!(
        small, large,
        "handoff query row counts and SQLite VM steps must remain invariant between N=10 and N=500 unrelated rows"
    );
    // Non-zero hits confirm target rows were actually queried and decoded.
    assert_eq!(small["agent_states_pk"].0, 1);
    assert_eq!(small["roots_pk"].0, 1);
    assert_eq!(small["roots_workspace_idx"].0, 1);
}

#[tokio::test]
async fn handoff_5843_v2_reverify_workspace_clears_old_occupancy_only_park_without_bulk_recovery() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let target = retained_cleanup_fixture(&host, "v2-old-occ-park-5843");
    let bystander = retained_cleanup_fixture(&host, "v2-bystander-park-5843");

    // Seed a bystander parked job to prove single-job recovery never bulk-resumes others.
    let (_, mut bystander_job, _) = host
        .begin_public_agent_deletion(&bystander.agent_id, false, "operator")
        .await
        .unwrap();
    bystander_job.phase = AgentDeletionPhase::Workspace;
    bystander_job.park_for_attention(
        AgentDeletionFailureKind::TerminalInvariant,
        "unrelated bystander stop".into(),
        Utc::now(),
    );
    db.agent_deletions().update(&bystander_job).unwrap();

    // Seed a policy v2 job previously parked solely on an old occupancy conflict
    // (with a stale mismatched occupancy row still in DB, NO #5597 legacy +00:00 row).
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
    let stale_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-v2-old-mismatch".into(),
        execution_root_id: format!("canonical_root:agent_home:{}", target.agent_id),
        workspace_id: format!("agent_home:{}", target.agent_id),
        holder_agent_id: "different-holder".into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: target.created_at,
        released_at: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO workspace_occupancies
             (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, NULL, ?6)",
            rusqlite::params![
                stale_occ.occupancy_id,
                stale_occ.execution_root_id,
                stale_occ.workspace_id,
                target.agent_id,
                target.created_at.to_rfc3339(),
                serde_json::to_string(&stale_occ)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();
    job.phase = AgentDeletionPhase::Workspace;
    job.attempts = 4;
    job.park_for_attention(
        AgentDeletionFailureKind::TerminalInvariant,
        "workspace handoff blocked: inconsistent workspace occupancy".into(),
        Utc::now(),
    );
    job.required_input = Some(AgentDeletionRequiredInput::OwnershipResolution);
    job.workspace_conflict = Some(crate::types::WorkspaceConflictDiagnostic {
        conflict_type: "workspace_occupancy_conflict".into(),
        execution_root_id: Some(format!("canonical_root:agent_home:{}", target.agent_id)),
        payload_execution_root_id: None,
        next_step: "inspect read-only".into(),
    });
    db.agent_deletions().update(&job).unwrap();

    // Explicit single-job reverify-workspace resumes ONLY the original job under v2
    // (preserving attempts and deletion_id) and completes without bulk recovery!
    let (_, resumed, _) = host
        .resolve_agent_deletion(
            &target.agent_id,
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: target.incarnation,
                deletion_id: job.deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(resumed.deletion_id, job.deletion_id);
    assert_eq!(resumed.status, AgentDeletionStatus::Pending);
    assert_eq!(resumed.phase, AgentDeletionPhase::Workspace);
    assert_eq!(resumed.attempts, 4);

    host.execute_deletion_job(resumed).await.unwrap();
    let (final_id, final_job) = host
        .operator_agent_deletion_status(&target.agent_id)
        .unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    let final_job = final_job.unwrap();
    assert_eq!(final_job.deletion_id, job.deletion_id);
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);

    // Bystander remained parked untouched.
    let (_, bystander_after) = host
        .operator_agent_deletion_status(&bystander.agent_id)
        .unwrap();
    assert_eq!(
        bystander_after.unwrap().status,
        AgentDeletionStatus::NeedsAttention
    );
    host.shutdown().await.unwrap();
}
