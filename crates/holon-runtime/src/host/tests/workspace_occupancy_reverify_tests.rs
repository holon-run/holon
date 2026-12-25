//! Isolated SQLite fixture acceptance tests for #5597:
//! - Canonical `codec::timestamp` writes from `projection_recovery` and
//!   `workspace_reconciliation`.
//! - Shared `released_at` consistency validation accepting canonical millisecond
//!   `Z` and legacy writer exact full-precision `+00:00` UTC, rejecting
//!   same-ms/different-ns, truncated `+00:00`, non-UTC, malformed, single-sided
//!   NULL, and holder/root/id/acquired_at mismatches.
//! - Historical `released_at < job.created_at` boundary preservation (no false
//!   blocking, no bulk rewrite, no extra healthy `deletion_resources` targets)
//!   vs `==` / `>` / active occupancy checks.
//! - First-attempt `NeedsAttention / TerminalInvariant / OwnershipResolution`
//!   (`workspace_occupancy_conflict`) parking with zero partial handoff.
//! - Explicit per-job `reverify_workspace` for both stalled Workspace classes
//!   (replicated Agent Home samples), restart non-auto-start, concurrent/post-
//!   completion idempotency, 409 fail-closed rejection, pre-execution evidence
//!   drift safe parking, and zero impact on coexisting #5450/#5453/#5574 jobs.

use super::*;
use crate::runtime_db::repositories::timestamp as canonical_timestamp;
use crate::types::{
    ActiveWorkspaceEntry, AgentDeletionFailureKind, AgentDeletionJob, AgentDeletionMode,
    AgentDeletionPhase, AgentDeletionRequiredInput, AgentDeletionResolution, AgentDeletionStatus,
    AuditEvent, ExecutionRootEntry, WorkspaceConflictDiagnostic, WorkspaceEntry,
    WorkspaceOccupancyRecord, WorktreeArtifactMetadata, WorktreeGeneration, WorktreeProvenance,
};
use chrono::{DateTime, Utc};
use std::path::PathBuf;

fn parse_utc(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

fn insert_raw_occupancy(
    db: &RuntimeDb,
    col_occ_id: &str,
    col_root_id: &str,
    col_workspace_id: &str,
    col_holder: &str,
    col_acquired: &str,
    col_released: Option<&str>,
    payload: &WorkspaceOccupancyRecord,
) {
    let payload_json = serde_json::to_string(payload).unwrap();
    db.transaction(|tx| {
        tx.execute(
            "INSERT OR REPLACE INTO workspace_occupancies
             (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, ?6, ?7)",
            rusqlite::params![
                col_occ_id,
                col_root_id,
                col_workspace_id,
                col_holder,
                col_acquired,
                col_released,
                payload_json,
            ],
        )?;
        Ok(())
    })
    .unwrap();
}

fn raw_occupancy_released_col(db: &RuntimeDb, occupancy_id: &str) -> Option<String> {
    db.with_read(|conn| {
        Ok(conn.query_row(
            "SELECT released_at FROM workspace_occupancies WHERE occupancy_id = ?1",
            [occupancy_id],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

async fn seed_deleting_agent_home_job(
    host: &RuntimeHost,
    agent_id: &str,
    deletion_id: &str,
    identity_created_at: DateTime<Utc>,
    job_created_at: DateTime<Utc>,
    status: AgentDeletionStatus,
    attempts: u32,
    failure_kind: Option<AgentDeletionFailureKind>,
    required_input: Option<AgentDeletionRequiredInput>,
    last_error: Option<String>,
    workspace_conflict: Option<WorkspaceConflictDiagnostic>,
) -> (AgentIdentityRecord, AgentDeletionJob) {
    let mut identity = retained_cleanup_fixture(host, agent_id);
    identity.created_at = identity_created_at;
    let db = host.runtime_db();
    db.transaction(|tx| crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &identity))
        .unwrap();

    // Seed a temporary invalid occupancy so the real deletion pipeline runs
    // Fence -> Quiesce -> Ingress -> Scheduler (writing the real settlement
    // proof and deletion_handoffs row) and parks cleanly at Workspace.
    let temp_occ_id = format!("occ-temp-park-{agent_id}");
    let temp_occ = WorkspaceOccupancyRecord {
        occupancy_id: temp_occ_id.clone(),
        execution_root_id: format!("canonical_root:agent_home:{agent_id}"),
        workspace_id: format!("agent_home:{agent_id}"),
        holder_agent_id: agent_id.into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: identity_created_at + chrono::Duration::milliseconds(1),
        released_at: Some(job_created_at - chrono::Duration::seconds(10)),
    };
    insert_raw_occupancy(
        db,
        &temp_occ_id,
        &temp_occ.execution_root_id,
        &temp_occ.workspace_id,
        agent_id,
        &canonical_timestamp(temp_occ.acquired_at),
        Some("not-a-timestamp"),
        &temp_occ,
    );

    let (_, real_job, _) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await
        .unwrap();
    // #5597 occupancy mismatch & legacy released_at reconstruction belong to
    // legacy policy_version = 1 jobs (under #5843 policy v2, stale/mismatched
    // occupancy never vetoes Workspace handoff).
    db.transaction(|tx| {
        tx.execute(
            "UPDATE deletion_handoffs SET policy_version = 1 WHERE deletion_id = ?1",
            [&real_job.deletion_id],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(host.execute_deletion_job(real_job).await.is_err());

    let (cur_identity, cur_job) = host.operator_agent_deletion_status(agent_id).unwrap();
    let mut job = cur_job.expect("parked deletion job");
    let old_deletion_id = job.deletion_id.clone();
    job.deletion_id = deletion_id.to_owned();
    job.status = status;
    job.phase = AgentDeletionPhase::Workspace;
    job.attempts = attempts;
    job.failure_kind = failure_kind;
    job.required_input = required_input;
    job.last_error = last_error;
    job.next_attempt_at = None;
    job.created_at = job_created_at;
    job.updated_at = job_created_at + chrono::Duration::minutes(20);
    job.workspace_conflict = workspace_conflict;
    job.workspace_reverify = None;

    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM workspace_occupancies WHERE occupancy_id = ?1",
            [&temp_occ_id],
        )?;
        tx.execute(
            "UPDATE deletion_handoffs SET deletion_id = ?1 WHERE deletion_id = ?2",
            rusqlite::params![&job.deletion_id, &old_deletion_id],
        )?;
        tx.execute(
            "UPDATE agent_deletion_jobs
             SET deletion_id = ?1, status = ?2, phase = 'workspace', created_at = ?3, updated_at = ?4, next_attempt_at = NULL, payload_json = ?5
             WHERE deletion_id = ?6",
            rusqlite::params![
                &job.deletion_id,
                serde_json::to_value(job.status)?.as_str().unwrap(),
                canonical_timestamp(job.created_at),
                canonical_timestamp(job.updated_at),
                serde_json::to_string(&job)?,
                &old_deletion_id,
            ],
        )?;
        Ok(())
    })
    .unwrap();
    (cur_identity, job)
}

#[tokio::test]
async fn projection_recovery_and_workspace_reconciliation_write_canonical_released_at() {
    let (home, host) = test_host();
    let db = host.runtime_db();

    // 1) projection_recovery writer path.
    let agent_id = "proj-recovery-writer";
    let identity = retained_cleanup_fixture(&host, agent_id);
    let missing_wt = home.path().join("missing-worktree");
    let wt_root_id = format!("git_worktree_root:ws-1:{}", missing_wt.display());
    let mut state = AgentState::new(agent_id);
    state.status = AgentStatus::AwakeIdle;
    state.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: "ws-1".into(),
        workspace_anchor: home.path().join("repo"),
        execution_root_id: wt_root_id.clone(),
        execution_root: missing_wt.clone(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: missing_wt.clone(),
        occupancy_id: Some("occ-proj-recovery".into()),
        projection_metadata: None,
    });
    db.transaction(|tx| crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state))
        .unwrap();
    db.execution_root_entries()
        .upsert(&ExecutionRootEntry {
            execution_root_id: wt_root_id.clone(),
            workspace_id: "ws-1".into(),
            filesystem_path: missing_wt.clone(),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            worktree: None,
            created_at: Utc::now(),
            removed_at: None,
        })
        .unwrap();
    let proj_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-proj-recovery".into(),
        execution_root_id: wt_root_id.clone(),
        workspace_id: "ws-1".into(),
        holder_agent_id: agent_id.into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: identity.created_at + chrono::Duration::milliseconds(1),
        released_at: None,
    };
    db.workspace_occupancies().upsert(&proj_occ).unwrap();
    let expected_occupancies = db
        .with_read(|conn| {
            crate::runtime_db::projection_recovery::active_root_occupancies(conn, &wt_root_id)
        })
        .unwrap();
    let cmd = crate::runtime_db::projection_recovery::ProjectionRecoveryCommand {
        agent_id: agent_id.into(),
        expected_incarnation: Some(identity.incarnation),
        expected_agent_state: Box::new(state),
        old_execution_root_id: wt_root_id.clone(),
        expected_occupancies,
        data_dir: host.config().data_dir.clone(),
        unavailable_reason: Some("directory_missing".into()),
        audit_event: AuditEvent::legacy(
            "projection_recovery_test",
            serde_json::json!({ "agent_id": agent_id }),
        ),
    };
    let commit = db.commit_projection_recovery(&cmd).unwrap();
    assert!(commit.applied);
    let raw_col = raw_occupancy_released_col(db, "occ-proj-recovery").expect("released_at written");
    let decoded = db
        .workspace_occupancies()
        .latest_all()
        .unwrap()
        .into_iter()
        .find(|o| o.occupancy_id == "occ-proj-recovery")
        .unwrap();
    assert_eq!(
        raw_col,
        canonical_timestamp(decoded.released_at.unwrap()),
        "projection_recovery must write canonical codec::timestamp millisecond Z"
    );
    assert!(raw_col.ends_with('Z'));

    // 2) workspace_reconciliation writer path.
    let dead_agent = "reconcile-dead-holder";
    let dead_identity = retained_cleanup_fixture(&host, dead_agent);
    let (_, dead_job, _) = host
        .begin_public_agent_deletion(dead_agent, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(dead_job).await.unwrap();

    let workspace = WorkspaceEntry::new("ws-reconcile", home.path().join("repo-rec"), None);
    db.workspace_entries().upsert(&workspace).unwrap();
    let now = Utc::now();
    let rec_root = ExecutionRootEntry {
        execution_root_id: "git_worktree_root:ws-reconcile:wt".into(),
        workspace_id: workspace.workspace_id.clone(),
        filesystem_path: home.path().join("wt-rec"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: None,
            registered_by_incarnation: None,
            authorized_agent_ids: Vec::new(),
            branch: None,
            branch_ref: None,
            head_commit: None,
            detached: true,
            requested_base_ref: None,
            resolved_base_commit: None,
            git_common_dir: None,
            git_dir: None,
            generation: Some(WorktreeGeneration {
                token: "gen-rec".into(),
                checkout_birth: now,
                repository_birth: now,
            }),
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
        created_at: now,
        removed_at: None,
    };
    db.execution_root_entries().upsert(&rec_root).unwrap();
    let rec_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-reconcile-writer".into(),
        execution_root_id: rec_root.execution_root_id.clone(),
        workspace_id: workspace.workspace_id.clone(),
        holder_agent_id: dead_agent.into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: dead_identity.created_at + chrono::Duration::milliseconds(1),
        released_at: None,
    };
    insert_raw_occupancy(
        db,
        &rec_occ.occupancy_id,
        &rec_occ.execution_root_id,
        &rec_occ.workspace_id,
        &rec_occ.holder_agent_id,
        &canonical_timestamp(rec_occ.acquired_at),
        None,
        &rec_occ,
    );
    let rec_outcome = db
        .release_reconciliation_occupancies(&workspace, &rec_root, "batch-1")
        .unwrap();
    assert!(matches!(
        rec_outcome,
        crate::runtime_db::workspace_reconciliation::ReconciliationReferences::Quiet {
            occupancies: ref proven,
            ..
        } if proven.len() == 1
    ));
    let raw_col =
        raw_occupancy_released_col(db, "occ-reconcile-writer").expect("released_at written");
    let decoded = db
        .workspace_occupancies()
        .latest_all()
        .unwrap()
        .into_iter()
        .find(|o| o.occupancy_id == "occ-reconcile-writer")
        .unwrap();
    assert_eq!(
        raw_col,
        canonical_timestamp(decoded.released_at.unwrap()),
        "workspace_reconciliation must write canonical codec::timestamp millisecond Z"
    );
    assert!(raw_col.ends_with('Z'));

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_accepts_legacy_and_canonical_released_at_preserving_boundaries_and_no_extra_targets(
) {
    let (home, host) = test_host();
    let db = host.runtime_db();

    // Replicate real Agent Home Sample 1 & Sample 2 timestamps:
    // - subagent_2f16e9bd029efb4 / occ_7ca39b02d325ee5
    // - subagent_5078f6e883217b5 / occ_eea05f08f991aa4
    let sample_specs = [
        (
            "sample_legacy_1",
            "occ_7ca39b02d325ee5",
            "2026-12-18T19:40:55.973Z",
            "2026-12-18T20:04:31.082354443Z",
            "2026-12-18T20:04:31.082354443+00:00",
        ),
        (
            "sample_legacy_2",
            "occ_eea05f08f991aa4",
            "2026-12-18T11:30:27.092Z",
            "2026-12-18T15:51:21.195896718Z",
            "2026-12-18T15:51:21.195896718+00:00",
        ),
    ];

    for (agent_id, occ_id, acquired_s, released_payload_s, released_col_s) in sample_specs {
        let identity = retained_cleanup_fixture(&host, agent_id);
        let root_id = format!("canonical_root:agent_home:{agent_id}");
        let ws_id = format!("agent_home:{agent_id}");
        let acquired = parse_utc(acquired_s);
        let released = parse_utc(released_payload_s);
        let occ = WorkspaceOccupancyRecord {
            occupancy_id: occ_id.into(),
            execution_root_id: root_id.clone(),
            workspace_id: ws_id.clone(),
            holder_agent_id: agent_id.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: acquired,
            released_at: Some(released),
        };
        insert_raw_occupancy(
            db,
            occ_id,
            &root_id,
            &ws_id,
            agent_id,
            &canonical_timestamp(acquired),
            Some(released_col_s),
            &occ,
        );

        // Also seed a healthy GitWorktreeRoot that this agent previously occupied
        // and released BEFORE job.created_at (using legacy +00:00). It must NOT
        // add a `deletion_resources` cleanup target!
        let hist_wt_id = format!("git_worktree_root:ws-hist:{agent_id}");
        let hist_wt = ExecutionRootEntry {
            execution_root_id: hist_wt_id.clone(),
            workspace_id: "ws-hist".into(),
            filesystem_path: home.path().join(format!("hist-wt-{agent_id}")),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            created_at: identity.created_at - chrono::Duration::seconds(10),
            removed_at: None,
            worktree: Some(WorktreeArtifactMetadata {
                provenance: WorktreeProvenance::RuntimeCreated,
                registered_by_agent_id: Some("other-owner".into()),
                registered_by_incarnation: Some(1),
                authorized_agent_ids: vec!["other-owner".into()],
                branch: Some("hist".into()),
                branch_ref: Some("refs/heads/hist".into()),
                head_commit: Some("0000000000000000000000000000000000000000".into()),
                detached: false,
                requested_base_ref: None,
                resolved_base_commit: None,
                git_common_dir: None,
                git_dir: None,
                generation: None,
                removal_intent: None,
                last_cleanup: None,
                availability: None,
            }),
        };
        db.execution_root_entries().upsert(&hist_wt).unwrap();
        let hist_occ_id = format!("occ-hist-wt-{agent_id}");
        let hist_acquired = identity.created_at + chrono::Duration::milliseconds(1);
        let hist_released = parse_utc("2026-12-18T12:00:00.123456789Z");
        let hist_occ = WorkspaceOccupancyRecord {
            occupancy_id: hist_occ_id.clone(),
            execution_root_id: hist_wt_id.clone(),
            workspace_id: "ws-hist".into(),
            holder_agent_id: agent_id.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: hist_acquired,
            released_at: Some(hist_released),
        };
        insert_raw_occupancy(
            db,
            &hist_occ_id,
            &hist_wt_id,
            "ws-hist",
            agent_id,
            &canonical_timestamp(hist_acquired),
            Some(&hist_released.to_rfc3339()),
            &hist_occ,
        );

        let (_, job, _) = host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await
            .unwrap();
        host.execute_deletion_job(job.clone()).await.unwrap();
        let (final_id, final_job) = host.operator_agent_deletion_status(agent_id).unwrap();
        assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
        assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);
        // Zero cleanup targets added from historical released_at < job.created_at occupancies.
        let resource_rows: i64 = db
            .with_read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM deletion_resources WHERE deletion_id = ?1",
                    [&job.deletion_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            resource_rows, 0,
            "{agent_id}: historical released_at < job.created_at must not add deletion_resources"
        );
    }

    // Check canonical Z, released_at == job.created_at, released_at > job.created_at,
    // and active occupancy (released_at IS NULL) boundaries!
    for (case, offset_ms, use_legacy_fmt, expect_candidate) in [
        ("canonical-before", Some(-5_000_i64), false, false),
        ("legacy-equal", Some(0_i64), true, true),
        ("legacy-after", Some(5_000_i64), true, true),
        ("active-current-incarnation", None, false, true),
    ] {
        let agent_id = format!("boundary-{case}");
        let identity_created = Utc::now() - chrono::Duration::seconds(30);
        let job_created = Utc::now() - chrono::Duration::seconds(10);
        let root_id = format!("git_worktree_root:ws-boundary:{case}");
        let acquired = identity_created + chrono::Duration::milliseconds(1);
        let released = offset_ms.map(|ms| {
            job_created
                + chrono::Duration::milliseconds(ms)
                + chrono::Duration::nanoseconds(if ms == 0 { 0 } else { 456_789 })
        });
        let col_released = released.map(|ts| {
            if use_legacy_fmt {
                ts.to_rfc3339()
            } else {
                canonical_timestamp(ts)
            }
        });
        let occ = WorkspaceOccupancyRecord {
            occupancy_id: format!("occ-{case}"),
            execution_root_id: root_id.clone(),
            workspace_id: "ws-boundary".into(),
            holder_agent_id: agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: acquired,
            released_at: released,
        };
        let (_handoff_id, handoff_job) = seed_deleting_agent_home_job(
            &host,
            &agent_id,
            &format!("del-boundary-{case}"),
            identity_created,
            job_created,
            AgentDeletionStatus::Running,
            1,
            None,
            None,
            None,
            None,
        )
        .await;
        insert_raw_occupancy(
            db,
            &occ.occupancy_id,
            &root_id,
            "ws-boundary",
            &agent_id,
            &canonical_timestamp(acquired),
            col_released.as_deref(),
            &occ,
        );
        // Verify Workspace handoff directly before Index phase purges private
        // workspace_occupancies rows so we can inspect exact released_at columns.
        crate::runtime_db::agent_deletion_cleanup::handoff::transfer_fixture(db, &handoff_job)
            .unwrap();
        let resource_rows: i64 = db
            .with_read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM deletion_resources WHERE deletion_id = ?1",
                    [&handoff_job.deletion_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        if expect_candidate {
            assert_eq!(
                resource_rows, 1,
                "{case}: expected unregistered candidate in deletion_resources"
            );
        } else {
            assert_eq!(
                resource_rows, 0,
                "{case}: released_at < job.created_at must not create deletion_resources"
            );
        }
        // Active occupancy must have been released during handoff with canonical timestamp.
        if offset_ms.is_none() {
            let released_col = raw_occupancy_released_col(db, &occ.occupancy_id);
            assert!(
                released_col.as_deref().is_some_and(|s| s.ends_with('Z')),
                "active occupancy released during handoff must use canonical Z"
            );
        } else if use_legacy_fmt {
            // Historical legacy row must NOT have been rewritten during handoff!
            assert_eq!(
                raw_occupancy_released_col(db, &occ.occupancy_id),
                col_released,
                "{case}: must not rewrite historical released_at row"
            );
        }
        let mut pending_job = handoff_job;
        pending_job.status = AgentDeletionStatus::Pending;
        db.agent_deletions().update(&pending_job).unwrap();
        host.execute_deletion_job(pending_job).await.unwrap();
    }

    // Active occupancy acquired BEFORE identity.created_at must still fail closed!
    {
        let agent_id = "active-prior-incarnation";
        let identity = retained_cleanup_fixture(&host, agent_id);
        let occ = WorkspaceOccupancyRecord {
            occupancy_id: "occ-prior-inc".into(),
            execution_root_id: "canonical_root:agent_home:active-prior-incarnation".into(),
            workspace_id: "agent_home:active-prior-incarnation".into(),
            holder_agent_id: agent_id.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: identity.created_at - chrono::Duration::seconds(5),
            released_at: None,
        };
        db.workspace_occupancies().upsert(&occ).unwrap();
        let (_, job, _) = host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await
            .unwrap();
        // Legacy policy v1 retains prior-incarnation active-occupancy rejection.
        db.transaction(|tx| {
            tx.execute(
                "UPDATE deletion_handoffs SET policy_version = 1 WHERE deletion_id = ?1",
                [&job.deletion_id],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(host.execute_deletion_job(job).await.is_err());
        let (_, parked) = host.operator_agent_deletion_status(agent_id).unwrap();
        let parked = parked.unwrap();
        assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
        assert_eq!(parked.attempts, 1);
        assert_eq!(
            parked
                .workspace_conflict
                .as_ref()
                .map(|c| c.conflict_type.as_str()),
            Some("workspace_occupancy_incarnation_unproven")
        );
    }

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn handoff_rejects_true_occupancy_mismatches_on_first_attempt_without_partial_handoff() {
    let (_home, host) = test_host();
    let db = host.runtime_db();

    let payload_released = parse_utc("2026-12-18T20:04:31.082354443Z");
    let acquired = parse_utc("2026-12-18T19:40:55.973Z");

    enum BadCase {
        SameMsDiffNsHigher,
        SameMsDiffNsLower,
        TruncatedMsWithOffset,
        NonUtcOffset,
        MalformedFormat,
        NullColPayloadSome,
        SomeColPayloadNull,
        HolderMismatch,
        RootMismatch,
        OccupancyIdMismatch,
        AcquiredAtMismatch,
    }

    let cases = [
        ("same-ms-diff-ns-high", BadCase::SameMsDiffNsHigher),
        ("same-ms-diff-ns-low", BadCase::SameMsDiffNsLower),
        ("truncated-ms-offset", BadCase::TruncatedMsWithOffset),
        ("non-utc-offset", BadCase::NonUtcOffset),
        ("malformed-format", BadCase::MalformedFormat),
        ("null-col-payload-some", BadCase::NullColPayloadSome),
        ("some-col-payload-null", BadCase::SomeColPayloadNull),
        ("holder-mismatch", BadCase::HolderMismatch),
        ("root-mismatch", BadCase::RootMismatch),
        ("occ-id-mismatch", BadCase::OccupancyIdMismatch),
        ("acquired-at-mismatch", BadCase::AcquiredAtMismatch),
    ];

    for (name, case) in cases {
        let agent_id = format!("reject-{name}");
        let identity = retained_cleanup_fixture(&host, &agent_id);
        let root_id = format!("canonical_root:agent_home:{agent_id}");
        let ws_id = format!("agent_home:{agent_id}");

        // Also insert a healthy active occupancy to prove ZERO partial handoff on rollback!
        let active_occ_id = format!("occ-active-{name}");
        let active_occ = WorkspaceOccupancyRecord {
            occupancy_id: active_occ_id.clone(),
            execution_root_id: root_id.clone(),
            workspace_id: ws_id.clone(),
            holder_agent_id: agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: identity.created_at + chrono::Duration::milliseconds(1),
            released_at: None,
        };
        db.workspace_occupancies().upsert(&active_occ).unwrap();

        let bad_occ_id = format!("occ-bad-{name}");
        let mut payload = WorkspaceOccupancyRecord {
            occupancy_id: bad_occ_id.clone(),
            execution_root_id: root_id.clone(),
            workspace_id: ws_id.clone(),
            holder_agent_id: agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: acquired,
            released_at: Some(payload_released),
        };
        let mut col_occ_id = bad_occ_id.clone();
        let mut col_root_id = root_id.clone();
        let mut col_holder = agent_id.clone();
        let mut col_acquired = canonical_timestamp(acquired);
        let mut col_released = Some(payload_released.to_rfc3339());

        match case {
            BadCase::SameMsDiffNsHigher => {
                col_released = Some("2026-12-18T20:04:31.082999999+00:00".into());
            }
            BadCase::SameMsDiffNsLower => {
                col_released = Some("2026-12-18T20:04:31.082000001+00:00".into());
            }
            BadCase::TruncatedMsWithOffset => {
                col_released = Some("2026-12-18T20:04:31.082+00:00".into());
            }
            BadCase::NonUtcOffset => {
                col_released = Some("2026-12-19T04:04:31.082354443+08:00".into());
            }
            BadCase::MalformedFormat => {
                col_released = Some("not-a-timestamp".into());
            }
            BadCase::NullColPayloadSome => {
                col_released = None;
            }
            BadCase::SomeColPayloadNull => {
                payload.released_at = None;
                col_released = Some("2026-12-18T20:04:31.082Z".into());
            }
            BadCase::HolderMismatch => {
                col_holder = "foreign-holder".into();
            }
            BadCase::RootMismatch => {
                col_root_id = format!("canonical_root:agent_home:wrong-{name}");
            }
            BadCase::OccupancyIdMismatch => {
                col_occ_id = format!("occ-col-wrong-{name}");
            }
            BadCase::AcquiredAtMismatch => {
                col_acquired = "2026-12-18T19:40:55.974Z".into();
            }
        }

        insert_raw_occupancy(
            db,
            &col_occ_id,
            &col_root_id,
            &ws_id,
            &col_holder,
            &col_acquired,
            col_released.as_deref(),
            &payload,
        );

        let (_, job, _) = host
            .begin_public_agent_deletion(&agent_id, false, "operator")
            .await
            .unwrap();
        // Pin to legacy policy v1 to preserve #5597 occupancy-mismatch rejection.
        db.transaction(|tx| {
            tx.execute(
                "UPDATE deletion_handoffs SET policy_version = 1 WHERE deletion_id = ?1",
                [&job.deletion_id],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(
            host.execute_deletion_job(job.clone()).await.is_err(),
            "{name}: must reject inconsistent occupancy"
        );

        let (_, parked) = host.operator_agent_deletion_status(&agent_id).unwrap();
        let parked = parked.unwrap();
        assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention, "{name}");
        assert_eq!(parked.phase, AgentDeletionPhase::Workspace, "{name}");
        assert_eq!(
            parked.failure_kind,
            Some(AgentDeletionFailureKind::TerminalInvariant),
            "{name}"
        );
        assert_eq!(
            parked.required_input,
            Some(AgentDeletionRequiredInput::OwnershipResolution),
            "{name}"
        );
        assert_eq!(
            parked.attempts, 1,
            "{name}: must park on first attempt with no retry budget burn"
        );
        assert!(
            parked.next_attempt_at.is_none(),
            "{name}: parked conflict must have no retry deadline"
        );
        let conflict = parked
            .workspace_conflict
            .as_ref()
            .expect("workspace_conflict diagnostic");
        assert_eq!(
            conflict.conflict_type, "workspace_occupancy_conflict",
            "{name}"
        );
        assert!(
            !conflict.next_step.contains("payload_json") && !conflict.next_step.contains('{'),
            "{name}: next_step must be sanitized and payload-free"
        );

        // Zero partial handoff: healthy active occupancy is STILL unreleased and handed_off_at IS NULL.
        assert!(
            raw_occupancy_released_col(db, &active_occ_id).is_none(),
            "{name}: active occupancy must remain untouched on rollback"
        );
        assert!(
            db.deletion_resource_counts(&job.deletion_id)
                .unwrap()
                .is_none(),
            "{name}: no deletion_resources written on rollback"
        );
    }

    // Restart must not auto-start any parked conflict job.
    assert_eq!(
        db.agent_deletions()
            .recover_running_jobs(Utc::now())
            .unwrap(),
        0
    );
    assert!(db
        .agent_deletions()
        .due_jobs(Utc::now() + chrono::Duration::hours(1), 64)
        .unwrap()
        .is_empty());

    // Under #5843 policy v2 (default), mismatched/stale occupancy alone MUST NOT
    // block Workspace handoff when effective permissions and exit are clean.
    {
        let v2_agent = "v2-ignores-mismatched-occupancy";
        let _identity = retained_cleanup_fixture(&host, v2_agent);
        let root_id = format!("canonical_root:agent_home:{v2_agent}");
        let ws_id = format!("agent_home:{v2_agent}");
        let bad_payload = WorkspaceOccupancyRecord {
            occupancy_id: "occ-v2-stale-mismatch".into(),
            execution_root_id: root_id.clone(),
            workspace_id: ws_id.clone(),
            holder_agent_id: "other-holder".into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: acquired,
            released_at: None,
        };
        insert_raw_occupancy(
            db,
            "occ-v2-stale-mismatch",
            &root_id,
            &ws_id,
            v2_agent,
            &canonical_timestamp(acquired),
            None,
            &bad_payload,
        );
        let (_, v2_job, _) = host
            .begin_public_agent_deletion(v2_agent, false, "operator")
            .await
            .unwrap();
        host.execute_deletion_job(v2_job).await.unwrap();
        let (final_id, final_job) = host.operator_agent_deletion_status(v2_agent).unwrap();
        assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
        assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);
    }

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn reverify_workspace_completes_both_stalled_classes_idempotently_and_preserves_other_historical_jobs(
) {
    let (_home, host) = test_host();
    let db = host.runtime_db();

    // Sample 1: Class 1 legacy RetryBudgetExhausted / AbandonDecision (attempts=50)
    let agent1 = "subagent_2f16e9bd029efb4";
    let del1 = "del_sample_legacy_budget_exhausted";
    let (id1, job1) = seed_deleting_agent_home_job(
        &host,
        agent1,
        del1,
        parse_utc("2026-12-18T19:40:55.000Z"),
        parse_utc("2026-12-18T20:16:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        50,
        Some(AgentDeletionFailureKind::RetryBudgetExhausted),
        Some(AgentDeletionRequiredInput::AbandonDecision),
        Some("deletion phase Workspace failed: inconsistent workspace occupancy".into()),
        None,
    )
    .await;
    let occ1_acquired = parse_utc("2026-12-18T19:40:55.973Z");
    let occ1_released = parse_utc("2026-12-18T20:04:31.082354443Z");
    insert_raw_occupancy(
        db,
        "occ_7ca39b02d325ee5",
        &format!("canonical_root:agent_home:{agent1}"),
        &format!("agent_home:{agent1}"),
        agent1,
        "2026-12-18T19:40:55.973Z",
        Some("2026-12-18T20:04:31.082354443+00:00"),
        &WorkspaceOccupancyRecord {
            occupancy_id: "occ_7ca39b02d325ee5".into(),
            execution_root_id: format!("canonical_root:agent_home:{agent1}"),
            workspace_id: format!("agent_home:{agent1}"),
            holder_agent_id: agent1.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: occ1_acquired,
            released_at: Some(occ1_released),
        },
    );

    // Sample 2: Class 2 TerminalInvariant / OwnershipResolution with workspace_occupancy_conflict (attempts=1)
    let agent2 = "subagent_5078f6e883217b5";
    let del2 = "del_sample_terminal_occupancy_conflict";
    let (id2, job2) = seed_deleting_agent_home_job(
        &host,
        agent2,
        del2,
        parse_utc("2026-12-18T11:30:27.000Z"),
        parse_utc("2026-12-18T16:15:03.000Z"),
        AgentDeletionStatus::NeedsAttention,
        1,
        Some(AgentDeletionFailureKind::TerminalInvariant),
        Some(AgentDeletionRequiredInput::OwnershipResolution),
        Some("workspace handoff blocked: inconsistent workspace occupancy".into()),
        Some(WorkspaceConflictDiagnostic {
            conflict_type: "workspace_occupancy_conflict".into(),
            execution_root_id: Some(format!("canonical_root:agent_home:{agent2}")),
            payload_execution_root_id: None,
            next_step: "inspect read-only".into(),
        }),
    )
    .await;
    let occ2_acquired = parse_utc("2026-12-18T11:30:27.092Z");
    let occ2_released = parse_utc("2026-12-18T15:51:21.195896718Z");
    insert_raw_occupancy(
        db,
        "occ_eea05f08f991aa4",
        &format!("canonical_root:agent_home:{agent2}"),
        &format!("agent_home:{agent2}"),
        agent2,
        "2026-12-18T11:30:27.092Z",
        Some("2026-12-18T15:51:21.195896718+00:00"),
        &WorkspaceOccupancyRecord {
            occupancy_id: "occ_eea05f08f991aa4".into(),
            execution_root_id: format!("canonical_root:agent_home:{agent2}"),
            workspace_id: format!("agent_home:{agent2}"),
            holder_agent_id: agent2.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: occ2_acquired,
            released_at: Some(occ2_released),
        },
    );

    // Coexisting unrelated historical jobs (#5450/#5453 worktree stops + #5574 root conflict):
    let (hist_wt_id1, hist_wt_job1) = seed_deleting_agent_home_job(
        &host,
        "hist_wt_identity_missing",
        "del_hist_wt_1",
        parse_utc("2026-12-17T10:00:00.000Z"),
        parse_utc("2026-12-17T11:00:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        1,
        Some(AgentDeletionFailureKind::TerminalInvariant),
        Some(AgentDeletionRequiredInput::OwnershipResolution),
        Some("worktree_identity_missing".into()),
        None,
    )
    .await;
    let (hist_wt_id2, hist_wt_job2) = seed_deleting_agent_home_job(
        &host,
        "hist_wt_foreign",
        "del_hist_wt_2",
        parse_utc("2026-12-17T10:00:00.000Z"),
        parse_utc("2026-12-17T11:00:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        1,
        Some(AgentDeletionFailureKind::TerminalInvariant),
        Some(AgentDeletionRequiredInput::OwnershipResolution),
        Some("foreign_or_unowned_worktree".into()),
        None,
    )
    .await;
    let (hist_root_id, hist_root_job) = seed_deleting_agent_home_job(
        &host,
        "hist_root_conflict",
        "del_hist_root_conflict",
        parse_utc("2026-12-17T10:00:00.000Z"),
        parse_utc("2026-12-17T11:00:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        1,
        Some(AgentDeletionFailureKind::TerminalInvariant),
        Some(AgentDeletionRequiredInput::OwnershipResolution),
        Some("inconsistent root registration (removed_at_mismatch)".into()),
        Some(WorkspaceConflictDiagnostic {
            conflict_type: "removed_at_mismatch".into(),
            execution_root_id: Some("root-conflict-1".into()),
            payload_execution_root_id: None,
            next_step: "use retain-conflicting-root".into(),
        }),
    )
    .await;

    // 1) Restart must NOT auto-start either stalled class or any historical job!
    assert_eq!(
        db.agent_deletions()
            .recover_running_jobs(Utc::now())
            .unwrap(),
        0
    );
    assert!(db
        .agent_deletions()
        .due_jobs(Utc::now() + chrono::Duration::hours(2), 32)
        .unwrap()
        .is_empty());

    // 2) Historical #5450/#5453 worktree stops and #5574 root conflict must reject reverify_workspace (409)!
    for (ident, job) in [
        (&hist_wt_id1, &hist_wt_job1),
        (&hist_wt_id2, &hist_wt_job2),
        (&hist_root_id, &hist_root_job),
    ] {
        let err = host
            .resolve_agent_deletion(
                &ident.agent_id,
                AgentDeletionResolution::ReverifyWorkspace {
                    incarnation: ident.incarnation,
                    deletion_id: job.deletion_id.clone(),
                },
                "operator",
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, PublicAgentError::DeleteForbidden { .. }),
            "historical job {} must return DeleteForbidden (409), got {err:?}",
            job.deletion_id
        );
        assert_eq!(
            db.agent_deletions()
                .latest_for_agent(&ident.agent_id)
                .unwrap()
                .unwrap(),
            *job
        );
    }

    // 3) Sample 1 (Class 1): concurrent replay of reverify_workspace must be idempotent!
    let decision1 = AgentDeletionResolution::ReverifyWorkspace {
        incarnation: id1.incarnation,
        deletion_id: del1.into(),
    };
    let (res_a, res_b) = tokio::join!(
        host.resolve_agent_deletion(agent1, decision1.clone(), "operator"),
        host.resolve_agent_deletion(agent1, decision1.clone(), "operator")
    );
    let (_, pending1_a, _) = res_a.unwrap();
    let (_, pending1_b, _) = res_b.unwrap();
    assert_eq!(pending1_a, pending1_b);
    assert_eq!(pending1_a.deletion_id, job1.deletion_id);
    assert_eq!(pending1_a.status, AgentDeletionStatus::Pending);
    assert_eq!(
        pending1_a.phase,
        AgentDeletionPhase::Workspace,
        "must not skip Workspace phase"
    );
    assert_eq!(
        pending1_a.attempts, 50,
        "must preserve attempts and not reset general retry budget"
    );
    assert_eq!(
        pending1_a
            .workspace_reverify
            .as_ref()
            .unwrap()
            .legacy_occupancy_ids,
        vec!["occ_7ca39b02d325ee5"]
    );
    // Execute worker -> completes with original deletion_id!
    host.execute_deletion_job(pending1_a.clone()).await.unwrap();
    let (done_id1, done_job1) = host.operator_agent_deletion_status(agent1).unwrap();
    let done_job1 = done_job1.unwrap();
    assert_eq!(done_id1.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job1.deletion_id, del1);
    assert_eq!(done_job1.status, AgentDeletionStatus::Completed);
    assert_eq!(done_job1.attempts, 51);
    assert!(done_job1.workspace_reverify.unwrap().consumed_at.is_some());

    // Post-completion replay for the exact same (agent, incarnation, deletion_id) is idempotent!
    let (_, replay_done1, _) = host
        .resolve_agent_deletion(agent1, decision1, "operator")
        .await
        .unwrap();
    assert_eq!(replay_done1.status, AgentDeletionStatus::Completed);
    assert_eq!(replay_done1.deletion_id, del1);

    // Exactly ONE audit event recorded for agent1 despite 3 total calls!
    let audits = serde_json::to_string(&db.audit_events().recent(None, 200).unwrap()).unwrap();
    assert_eq!(
        audits
            .matches("agent_deletion_workspace_reverified")
            .count(),
        1
    );

    // 4) Sample 2 (Class 2): explicit reverify_workspace -> completes with original deletion_id!
    let decision2 = AgentDeletionResolution::ReverifyWorkspace {
        incarnation: id2.incarnation,
        deletion_id: del2.into(),
    };
    let (_, pending2, _) = host
        .resolve_agent_deletion(agent2, decision2, "operator")
        .await
        .unwrap();
    assert_eq!(pending2.deletion_id, job2.deletion_id);
    assert_eq!(pending2.status, AgentDeletionStatus::Pending);
    assert_eq!(pending2.phase, AgentDeletionPhase::Workspace);
    assert_eq!(pending2.attempts, 1, "must not reset attempts");
    host.execute_deletion_job(pending2).await.unwrap();
    let (done_id2, done_job2) = host.operator_agent_deletion_status(agent2).unwrap();
    let done_job2 = done_job2.unwrap();
    assert_eq!(done_id2.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job2.deletion_id, del2);
    assert_eq!(done_job2.status, AgentDeletionStatus::Completed);
    assert_eq!(done_job2.attempts, 2);
    assert!(done_job2.workspace_reverify.unwrap().consumed_at.is_some());

    // 5) Coexisting historical #5450/#5453 and #5574 jobs remained 100% untouched!
    for (ident, original_job) in [
        (&hist_wt_id1, &hist_wt_job1),
        (&hist_wt_id2, &hist_wt_job2),
        (&hist_root_id, &hist_root_job),
    ] {
        let (cur_id, cur_job) = host
            .operator_agent_deletion_status(&ident.agent_id)
            .unwrap();
        assert_eq!(cur_id.status, AgentRegistryStatus::Deleting);
        assert_eq!(cur_job.unwrap(), *original_job);
    }

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn reverify_workspace_rejects_bad_scope_missing_evidence_other_conflicts_and_parks_on_drift()
{
    let (_home, host) = test_host();
    let db = host.runtime_db();

    // Case A: Class 1 job with matching last_error string, but NO legacy +00:00 occupancy row
    // in DB -> MUST reject (cannot rely on last_error alone)!
    let (id_no_legacy, job_no_legacy) = seed_deleting_agent_home_job(
        &host,
        "no-legacy-evidence",
        "del-no-legacy",
        parse_utc("2026-12-18T19:00:00.000Z"),
        parse_utc("2026-12-18T20:00:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        50,
        Some(AgentDeletionFailureKind::RetryBudgetExhausted),
        Some(AgentDeletionRequiredInput::AbandonDecision),
        Some("deletion phase Workspace failed: inconsistent workspace occupancy".into()),
        None,
    )
    .await;
    // Insert only a canonical Z row (NOT legacy +00:00).
    let canon_ts = parse_utc("2026-12-18T19:30:00.123456789Z");
    insert_raw_occupancy(
        db,
        "occ-canonical-only",
        "canonical_root:agent_home:no-legacy-evidence",
        "agent_home:no-legacy-evidence",
        "no-legacy-evidence",
        "2026-12-18T19:10:00.000Z",
        Some(&canonical_timestamp(canon_ts)),
        &WorkspaceOccupancyRecord {
            occupancy_id: "occ-canonical-only".into(),
            execution_root_id: "canonical_root:agent_home:no-legacy-evidence".into(),
            workspace_id: "agent_home:no-legacy-evidence".into(),
            holder_agent_id: "no-legacy-evidence".into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: parse_utc("2026-12-18T19:10:00.000Z"),
            released_at: Some(canon_ts),
        },
    );
    let err = host
        .resolve_agent_deletion(
            "no-legacy-evidence",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_no_legacy.incarnation,
                deletion_id: "del-no-legacy".into(),
            },
            "operator",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, PublicAgentError::DeleteForbidden { ref reason, .. } if reason.contains("cannot reconstruct legacy released_at")),
        "must reject when no legacy row exists: {err:?}"
    );
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent("no-legacy-evidence")
            .unwrap()
            .unwrap(),
        job_no_legacy
    );

    // Case B: Unrelated RetryBudgetExhausted error ("database is locked") even with a legacy row -> MUST reject!
    let (id_unrelated_err, job_unrelated_err) = seed_deleting_agent_home_job(
        &host,
        "unrelated-retry-error",
        "del-unrelated-retry",
        parse_utc("2026-12-18T19:00:00.000Z"),
        parse_utc("2026-12-18T20:00:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        50,
        Some(AgentDeletionFailureKind::RetryBudgetExhausted),
        Some(AgentDeletionRequiredInput::AbandonDecision),
        Some("deletion phase Workspace failed: database is locked".into()),
        None,
    )
    .await;
    insert_raw_occupancy(
        db,
        "occ-unrelated-retry",
        "canonical_root:agent_home:unrelated-retry-error",
        "agent_home:unrelated-retry-error",
        "unrelated-retry-error",
        "2026-12-18T19:10:00.000Z",
        Some(&canon_ts.to_rfc3339()),
        &WorkspaceOccupancyRecord {
            occupancy_id: "occ-unrelated-retry".into(),
            execution_root_id: "canonical_root:agent_home:unrelated-retry-error".into(),
            workspace_id: "agent_home:unrelated-retry-error".into(),
            holder_agent_id: "unrelated-retry-error".into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: parse_utc("2026-12-18T19:10:00.000Z"),
            released_at: Some(canon_ts),
        },
    );
    let err = host
        .resolve_agent_deletion(
            "unrelated-retry-error",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_unrelated_err.incarnation,
                deletion_id: "del-unrelated-retry".into(),
            },
            "operator",
        )
        .await
        .unwrap_err();
    assert!(matches!(err, PublicAgentError::DeleteForbidden { .. }));
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent("unrelated-retry-error")
            .unwrap()
            .unwrap(),
        job_unrelated_err
    );

    // Case C: Wrong deletion_id, wrong incarnation, and coexisting real occupancy mismatch -> 409 no side effects!
    let (id_drift, job_drift) = seed_deleting_agent_home_job(
        &host,
        "drift-agent",
        "del-drift",
        parse_utc("2026-12-18T19:00:00.000Z"),
        parse_utc("2026-12-18T20:00:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        50,
        Some(AgentDeletionFailureKind::RetryBudgetExhausted),
        Some(AgentDeletionRequiredInput::AbandonDecision),
        Some("deletion phase Workspace failed: inconsistent workspace occupancy".into()),
        None,
    )
    .await;
    let drift_released = parse_utc("2026-12-18T19:45:00.123456789Z");
    insert_raw_occupancy(
        db,
        "occ-drift-legacy",
        "canonical_root:agent_home:drift-agent",
        "agent_home:drift-agent",
        "drift-agent",
        "2026-12-18T19:10:00.000Z",
        Some(&drift_released.to_rfc3339()),
        &WorkspaceOccupancyRecord {
            occupancy_id: "occ-drift-legacy".into(),
            execution_root_id: "canonical_root:agent_home:drift-agent".into(),
            workspace_id: "agent_home:drift-agent".into(),
            holder_agent_id: "drift-agent".into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: parse_utc("2026-12-18T19:10:00.000Z"),
            released_at: Some(drift_released),
        },
    );

    // Wrong deletion_id -> 409
    assert!(matches!(
        host.resolve_agent_deletion(
            "drift-agent",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_drift.incarnation,
                deletion_id: "wrong-deletion-id".into(),
            },
            "operator",
        )
        .await,
        Err(PublicAgentError::DeleteForbidden { .. })
    ));
    // Wrong incarnation -> 409
    assert!(matches!(
        host.resolve_agent_deletion(
            "drift-agent",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_drift.incarnation + 99,
                deletion_id: "del-drift".into(),
            },
            "operator",
        )
        .await,
        Err(PublicAgentError::DeleteForbidden { .. })
    ));
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent("drift-agent")
            .unwrap()
            .unwrap(),
        job_drift
    );

    // Add a second truly conflicting occupancy row -> preflight rejects with 409!
    insert_raw_occupancy(
        db,
        "occ-drift-real-conflict",
        "canonical_root:agent_home:drift-agent",
        "agent_home:drift-agent",
        "drift-agent",
        "2026-12-18T19:10:00.000Z",
        Some("2026-12-18T19:45:00.123999999+00:00"),
        &WorkspaceOccupancyRecord {
            occupancy_id: "occ-drift-real-conflict".into(),
            execution_root_id: "canonical_root:agent_home:drift-agent".into(),
            workspace_id: "agent_home:drift-agent".into(),
            holder_agent_id: "drift-agent".into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: parse_utc("2026-12-18T19:10:00.000Z"),
            released_at: Some(drift_released),
        },
    );
    assert!(matches!(
        host.resolve_agent_deletion(
            "drift-agent",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_drift.incarnation,
                deletion_id: "del-drift".into(),
            },
            "operator",
        )
        .await,
        Err(PublicAgentError::DeleteForbidden { .. })
    ));
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent("drift-agent")
            .unwrap()
            .unwrap(),
        job_drift
    );
    // Remove the second conflicting row so reverify succeeds, then mutate evidence BEFORE worker executes!
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM workspace_occupancies WHERE occupancy_id = 'occ-drift-real-conflict'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    let (_, pending_drift, _) = host
        .resolve_agent_deletion(
            "drift-agent",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_drift.incarnation,
                deletion_id: "del-drift".into(),
            },
            "operator",
        )
        .await
        .unwrap();
    assert_eq!(pending_drift.status, AgentDeletionStatus::Pending);

    // Drift evidence before worker execution: insert an active occupancy for drift-agent!
    let drifted_active_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-drifted-active".into(),
        execution_root_id: "canonical_root:agent_home:drift-agent".into(),
        workspace_id: "agent_home:drift-agent".into(),
        holder_agent_id: "drift-agent".into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: id_drift.created_at + chrono::Duration::seconds(1),
        released_at: None,
    };
    insert_raw_occupancy(
        db,
        &drifted_active_occ.occupancy_id,
        &drifted_active_occ.execution_root_id,
        &drifted_active_occ.workspace_id,
        &drifted_active_occ.holder_agent_id,
        &canonical_timestamp(drifted_active_occ.acquired_at),
        None,
        &drifted_active_occ,
    );

    // Worker executes -> detects evidence drift, rolls back cleanly, invalidates receipt, parks safely!
    assert!(host.execute_deletion_job(pending_drift).await.is_err());
    let (_, reparked) = host.operator_agent_deletion_status("drift-agent").unwrap();
    let reparked = reparked.unwrap();
    assert_eq!(reparked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(reparked.phase, AgentDeletionPhase::Workspace);
    assert_eq!(
        reparked.failure_kind,
        Some(AgentDeletionFailureKind::TerminalInvariant)
    );
    assert_eq!(
        reparked.required_input,
        Some(AgentDeletionRequiredInput::OwnershipResolution)
    );
    assert!(reparked.next_attempt_at.is_none());
    assert_eq!(
        reparked
            .workspace_conflict
            .as_ref()
            .map(|c| c.conflict_type.as_str()),
        Some("workspace_reverify_evidence_changed")
    );
    let receipt = reparked.workspace_reverify.as_ref().unwrap();
    assert!(receipt.consumed_at.is_none());
    assert!(receipt.invalidated_at.is_some());
    // Active occupancy was NOT released because handoff rolled back completely!
    assert!(raw_occupancy_released_col(db, "occ-drifted-active").is_none());

    // After inspecting the drifted evidence, operator can re-submit reverify_workspace
    // on the invalidated workspace_reverify_evidence_changed re-park: it re-runs full
    // preflight + legacy reconstruction, issues a fresh receipt without resetting
    // attempts, and completes the original deletion_id cleanly!
    let old_digest = receipt.evidence_sha256.clone();
    let (_, re_pending, _) = host
        .resolve_agent_deletion(
            "drift-agent",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_drift.incarnation,
                deletion_id: "del-drift".into(),
            },
            "operator",
        )
        .await
        .unwrap();
    assert_eq!(re_pending.status, AgentDeletionStatus::Pending);
    assert_eq!(re_pending.phase, AgentDeletionPhase::Workspace);
    assert_eq!(
        re_pending.attempts, reparked.attempts,
        "re-submitting after drift must not reset attempts"
    );
    let fresh_receipt = re_pending.workspace_reverify.as_ref().unwrap();
    assert!(fresh_receipt.invalidated_at.is_none());
    assert!(fresh_receipt.consumed_at.is_none());
    assert_ne!(fresh_receipt.evidence_sha256, old_digest);
    host.execute_deletion_job(re_pending).await.unwrap();
    let (done_id, done_job) = host.operator_agent_deletion_status("drift-agent").unwrap();
    let done_job = done_job.unwrap();
    assert_eq!(done_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job.deletion_id, "del-drift");
    assert_eq!(done_job.status, AgentDeletionStatus::Completed);
    assert!(done_job.workspace_reverify.unwrap().consumed_at.is_some());

    // A spoofed workspace_reverify_evidence_changed job WITHOUT an invalidated receipt
    // for the same incarnation must still be rejected with 409!
    let (id_spoof, job_spoof) = seed_deleting_agent_home_job(
        &host,
        "spoof-drift-agent",
        "del-spoof-drift",
        parse_utc("2026-12-18T19:00:00.000Z"),
        parse_utc("2026-12-18T20:00:00.000Z"),
        AgentDeletionStatus::NeedsAttention,
        1,
        Some(AgentDeletionFailureKind::TerminalInvariant),
        Some(AgentDeletionRequiredInput::OwnershipResolution),
        Some("spoofed drift".into()),
        Some(WorkspaceConflictDiagnostic {
            conflict_type: "workspace_reverify_evidence_changed".into(),
            execution_root_id: None,
            payload_execution_root_id: None,
            next_step: "inspect".into(),
        }),
    )
    .await;
    insert_raw_occupancy(
        db,
        "occ-spoof-legacy",
        "canonical_root:agent_home:spoof-drift-agent",
        "agent_home:spoof-drift-agent",
        "spoof-drift-agent",
        "2026-12-18T19:10:00.000Z",
        Some(&drift_released.to_rfc3339()),
        &WorkspaceOccupancyRecord {
            occupancy_id: "occ-spoof-legacy".into(),
            execution_root_id: "canonical_root:agent_home:spoof-drift-agent".into(),
            workspace_id: "agent_home:spoof-drift-agent".into(),
            holder_agent_id: "spoof-drift-agent".into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: parse_utc("2026-12-18T19:10:00.000Z"),
            released_at: Some(drift_released),
        },
    );
    assert!(matches!(
        host.resolve_agent_deletion(
            "spoof-drift-agent",
            AgentDeletionResolution::ReverifyWorkspace {
                incarnation: id_spoof.incarnation,
                deletion_id: "del-spoof-drift".into(),
            },
            "operator",
        )
        .await,
        Err(PublicAgentError::DeleteForbidden { .. })
    ));
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent("spoof-drift-agent")
            .unwrap()
            .unwrap(),
        job_spoof
    );

    host.shutdown().await.unwrap();
}
