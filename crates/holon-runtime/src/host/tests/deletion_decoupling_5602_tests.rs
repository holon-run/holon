//! Synthetic isolated acceptance tests for #5602 (Plan A):
//! - Decision table (all 4 rows), occupancy-only & mixed samples, non-widening
//!   of conflict-retention exemptions;
//! - Handoff write failure injection (revocation, deletion_resources, audit,
//!   handed_off_at) and pre/post-commit crash recovery + contradiction parking;
//! - Same-name reincarnation isolation, same-path new checkout, version drift,
//!   late cleanup, concurrent duplicate retries, and Git-unknown verification;
//! - Legacy/v1 default preservation, explicit read-only preflight + audited
//!   policy migration (1 -> 2), and rejection of unversioned / already-handed-off /
//!   missing-evidence / post-preflight-drift / #5597 bypass cases.

use super::*;
use crate::deletion::DeletionResourcesFilter;
use crate::runtime_db::agent_deletion_cleanup::{handoff, purge_private_history, settle_execution};
use crate::types::{
    AgentDeletionFailureKind, AgentDeletionPhase, AgentDeletionRequiredInput,
    AgentDeletionResolution, AgentDeletionStatus, ExecutionRootEntry, WorkspaceOccupancyRecord,
    WorktreeArtifactMetadata, WorktreeProvenance,
};

fn init_temp_git_repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-m",
        "fixture",
    ]);
    repo
}

fn git_in(repo: &Path, args: &[&str]) -> std::process::Output {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

async fn wait_for_settled_resources(
    host: &RuntimeHost,
    deletion_id: &str,
    incarnation: u64,
    expected_len: usize,
) -> Vec<holon_client::wire::DeletionResource> {
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let rows = host
                .operator_deletion_resources(Some((deletion_id, incarnation)))
                .unwrap();
            if rows.len() == expected_len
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
    .unwrap()
}

fn handoff_audit_payloads(db: &RuntimeDb, deletion_id: &str) -> Vec<serde_json::Value> {
    db.audit_events()
        .recent(None, 200)
        .unwrap()
        .into_iter()
        .filter(|event| {
            event.kind == "agent_deletion_workspace_handed_off"
                && event.data["deletion_id"].as_str() == Some(deletion_id)
        })
        .map(|event| event.data)
        .collect()
}

#[tokio::test]
async fn decision_table_rows_occupancy_only_and_mixed_samples() -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let dir = tempdir()?;
    let repo = init_temp_git_repo(dir.path());

    // === Part A: Row 1 (unrelated released history counted, not rewritten;
    // released_at >= job.created_at NOT excluded) + Row 2 (mixed shared, dirty,
    // occupancy-only unowned, occupancy-only missing registration, clean owned) ===
    let child = retained_cleanup_fixture(&host, "mixed-5602");
    let agent = child.agent_id.clone();
    let peer = retained_cleanup_fixture(&host, "peer-5602");

    // 1. Clean owned root -> handed off and removed post-completion
    let clean_wt = dir.path().join("clean");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "clean-5602",
            clean_wt.to_str().unwrap(),
        ],
    );
    let mut clean_root = register_deletion_worktree_fixture(&host, &child, &repo, &clean_wt);
    clean_root.execution_root_id = "er-clean".into();
    db.execution_root_entries().upsert(&clean_root)?;

    // 2. Dirty owned root -> handed off, retained as dirty (retryable)
    let dirty_wt = dir.path().join("dirty");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "dirty-5602",
            dirty_wt.to_str().unwrap(),
        ],
    );
    std::fs::write(dirty_wt.join("uncommitted.txt"), "keep-me")?;
    let mut dirty_root = register_deletion_worktree_fixture(&host, &child, &repo, &dirty_wt);
    dirty_root.execution_root_id = "er-dirty".into();
    db.execution_root_entries().upsert(&dirty_root)?;

    // 3. Shared root (authorized with peer + peer active occupancy) ->
    // target revoked, peer untouched, retained as shared
    let shared_wt = dir.path().join("shared");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "shared-5602",
            shared_wt.to_str().unwrap(),
        ],
    );
    let mut shared_root = register_deletion_worktree_fixture(&host, &child, &repo, &shared_wt);
    shared_root.execution_root_id = "er-shared".into();
    shared_root
        .worktree
        .as_mut()
        .unwrap()
        .authorized_agent_ids
        .push(peer.agent_id.clone());
    db.execution_root_entries().upsert(&shared_root)?;
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-peer-shared".into(),
            execution_root_id: "er-shared".into(),
            workspace_id: shared_root.workspace_id.clone(),
            holder_agent_id: peer.agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        })?;
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-target-shared".into(),
            execution_root_id: "er-shared".into(),
            workspace_id: shared_root.workspace_id.clone(),
            holder_agent_id: agent.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        })?;

    // 4. Occupancy-only root with worktree metadata missing -> retained as ownership_unproven
    let occ_only_wt = dir.path().join("occ-only");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "occ-only-5602",
            occ_only_wt.to_str().unwrap(),
        ],
    );
    let mut occ_only_root = register_deletion_worktree_fixture(&host, &child, &repo, &occ_only_wt);
    occ_only_root.execution_root_id = "er-occ-only".into();
    occ_only_root.worktree = None;
    db.execution_root_entries().upsert(&occ_only_root)?;
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-only-active".into(),
            execution_root_id: "er-occ-only".into(),
            workspace_id: occ_only_root.workspace_id.clone(),
            holder_agent_id: agent.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        })?;

    // 5. Occupancy-only missing registration -> retained as registration_missing
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-missing-reg".into(),
            execution_root_id: "er-missing-reg".into(),
            workspace_id: clean_root.workspace_id.clone(),
            holder_agent_id: agent.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        })?;

    // 6. Row 1: Historical released occupancy BEFORE job.created_at (must be counted, NOT added as candidate, NOT rewritten)
    let hist_acquired = child.created_at + chrono::Duration::milliseconds(1);
    let hist_released = hist_acquired + chrono::Duration::milliseconds(5);
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-hist-unrelated".into(),
            execution_root_id: "er-hist-unrelated".into(),
            workspace_id: clean_root.workspace_id.clone(),
            holder_agent_id: agent.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: hist_acquired,
            released_at: Some(hist_released),
        })?;

    // Admit deletion (after hist_released)
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let (_, job, _) = host
        .begin_public_agent_deletion(&agent, false, "operator")
        .await?;
    let deletion_id = job.deletion_id.clone();

    // 7. Row 1 negative check: released occupancy with released_at >= job.created_at
    // MUST NOT be excluded solely because released_at is present!
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-released-after-admit".into(),
            execution_root_id: "er-released-after-admit".into(),
            workspace_id: clean_root.workspace_id.clone(),
            holder_agent_id: agent.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: job.created_at,
            released_at: Some(job.created_at + chrono::Duration::milliseconds(1)),
        })?;

    host.execute_deletion_job(job).await?;

    // Identity completed without waiting on Git or failing on dirty/shared/unowned roots.
    let (final_id, final_job) = host.operator_agent_deletion_status(&agent)?;
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(
        final_job.as_ref().unwrap().status,
        AgentDeletionStatus::Completed
    );

    // Target's authorization removed from shared root, while peer remains authorized and occupied.
    let saved_shared = db.execution_root_entries().get("er-shared")?.unwrap();
    let shared_auth = &saved_shared.worktree.as_ref().unwrap().authorized_agent_ids;
    assert!(!shared_auth.contains(&agent));
    assert!(shared_auth.contains(&peer.agent_id));
    let peer_occ = db
        .workspace_occupancies()
        .latest_all()?
        .into_iter()
        .find(|o| o.occupancy_id == "occ-peer-shared")
        .unwrap();
    assert!(
        peer_occ.released_at.is_none(),
        "peer occupancy must remain untouched"
    );

    // Minimal handoff audit recorded skipped historical occupancy count = 1, policy_version = 2.
    let audits = handoff_audit_payloads(db, &deletion_id);
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["policy_version"], 2);
    assert_eq!(audits[0]["skipped_historical_occupancy_count"], 1);
    assert_eq!(audits[0]["git_mutated"], false);

    // All 6 handed-off roots settle properly (er-hist-unrelated is NOT in deletion_resources!).
    let settled = wait_for_settled_resources(&host, &deletion_id, child.incarnation, 6).await;
    let by_root: std::collections::BTreeMap<_, _> = settled
        .iter()
        .map(|r| (r.execution_root_id.as_str(), r))
        .collect();
    assert!(!by_root.contains_key("er-hist-unrelated"));
    assert_eq!(by_root["er-clean"].status, "removed");
    assert!(!clean_wt.exists());
    assert_eq!(by_root["er-dirty"].status, "retained");
    assert_eq!(by_root["er-dirty"].reason.as_deref(), Some("dirty"));
    assert!(by_root["er-dirty"].retryable);
    assert!(by_root["er-dirty"].disposal_allowed);
    assert!(dirty_wt.join("uncommitted.txt").exists());
    assert_eq!(by_root["er-shared"].status, "retained");
    assert_eq!(by_root["er-shared"].reason.as_deref(), Some("shared"));
    assert!(shared_wt.exists());
    assert_eq!(by_root["er-occ-only"].status, "retained");
    assert_eq!(
        by_root["er-occ-only"].reason.as_deref(),
        Some("ownership_unproven")
    );
    assert!(!by_root["er-occ-only"].retryable);
    assert_eq!(
        by_root["er-occ-only"].evidence_basis.as_deref(),
        Some("occupancy_only_missing_worktree_metadata")
    );
    assert!(occ_only_wt.exists());
    assert_eq!(by_root["er-missing-reg"].status, "retained");
    assert_eq!(
        by_root["er-missing-reg"].reason.as_deref(),
        Some("registration_missing")
    );
    assert!(!by_root["er-missing-reg"].retryable);
    assert_eq!(by_root["er-released-after-admit"].status, "retained");
    assert_eq!(
        by_root["er-released-after-admit"].reason.as_deref(),
        Some("registration_missing")
    );

    // === Part B: Row 3 — Indistinguishable holder / single-sided released_at mismatch &
    // unproven active occupancy & bare conflict-retention row non-widening ===
    let blocked_mismatch = retained_cleanup_fixture(&host, "mismatch-occ-5602");
    let now_occ = Utc::now();
    let mismatch_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-mismatch-holder".into(),
        execution_root_id: "er-mismatch".into(),
        workspace_id: clean_root.workspace_id.clone(),
        holder_agent_id: "other-holder".into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: now_occ,
        released_at: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO workspace_occupancies
             (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, NULL, ?6)",
            rusqlite::params![
                mismatch_occ.occupancy_id,
                mismatch_occ.execution_root_id,
                mismatch_occ.workspace_id,
                blocked_mismatch.agent_id,
                now_occ.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                serde_json::to_string(&mismatch_occ)?,
            ],
        )?;
        Ok(())
    })?;
    let (_, mismatch_job, _) = host
        .begin_public_agent_deletion(&blocked_mismatch.agent_id, false, "operator")
        .await?;
    let _ = host.execute_deletion_job(mismatch_job).await;
    let (_, parked_inv) = host.operator_agent_deletion_status(&blocked_mismatch.agent_id)?;
    let parked_inv = parked_inv.unwrap();
    assert_eq!(parked_inv.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked_inv.phase, AgentDeletionPhase::Workspace);
    assert_eq!(
        parked_inv
            .workspace_conflict
            .as_ref()
            .unwrap()
            .conflict_type,
        "workspace_occupancy_conflict"
    );

    // Bare `registration_conflict_retained` row without an approved `workspace_conflict_resolution`
    // receipt MUST NOT satisfy revocation or widen `ensure_tree_admission_for_root_tx` exemption!
    let bare_agent = retained_cleanup_fixture(&host, "bare-retain-5602");
    let bare_wt = dir.path().join("bare");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "bare-5602",
            bare_wt.to_str().unwrap(),
        ],
    );
    let mut bare_root = register_deletion_worktree_fixture(&host, &bare_agent, &repo, &bare_wt);
    bare_root.execution_root_id = "er-bare-retain".into();
    db.execution_root_entries().upsert(&bare_root)?;
    let (_, bare_job, _) = host
        .begin_public_agent_deletion(&bare_agent.agent_id, false, "operator")
        .await?;
    settle_execution(db, &bare_agent.agent_id, bare_agent.incarnation, Utc::now())?;
    // Forge a bare handed_off_at + registration_conflict_retained row WITHOUT
    // revoking authorized_agent_ids and WITHOUT a workspace_conflict_resolution receipt.
    let now_s = Utc::now().to_rfc3339();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE deletion_handoffs SET handed_off_at = ?2 WHERE deletion_id = ?1",
            rusqlite::params![bare_job.deletion_id, now_s],
        )?;
        tx.execute(
            "INSERT INTO deletion_resources(deletion_id, incarnation, execution_root_id, status, reason, updated_at)
             VALUES (?1, ?2, 'er-bare-retain', 'retained', 'registration_conflict_retained', ?3)",
            rusqlite::params![bare_job.deletion_id, bare_agent.incarnation, now_s],
        )?;
        Ok(())
    })?;
    // Both handoff re-check AND reclamation admission MUST reject this forged retention!
    assert!(
        handoff::transfer_fixture(db, &bare_job).is_err(),
        "bare conflict-retention row must NOT prove revocation"
    );
    let admission_err = db
        .transaction(|tx| {
            holon_storage::reclamation::ensure_root_admission_tx(tx, "er-bare-retain")
        })
        .expect_err("bare conflict-retention row must NOT widen admission exemption");
    assert!(
        admission_err.to_string().contains("agent_cleanup_fenced"),
        "{admission_err}"
    );

    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn handoff_write_failure_injection_and_crash_recovery_both_sides_of_commit() -> Result<()> {
    let (_home, host) = test_host();
    let config = (*host.config()).clone();
    let child = retained_cleanup_fixture(&host, "crash-5602");
    let agent = child.agent_id.clone();
    let dir = tempdir()?;
    let repo = init_temp_git_repo(dir.path());

    let wt = dir.path().join("crash-wt");
    git_in(
        &repo,
        &["worktree", "add", "-b", "crash-5602", wt.to_str().unwrap()],
    );
    let mut root = register_deletion_worktree_fixture(&host, &child, &repo, &wt);
    root.execution_root_id = "er-crash-wt".into();
    let db = host.runtime_db();
    db.execution_root_entries().upsert(&root)?;
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-crash".into(),
            execution_root_id: "er-crash-wt".into(),
            workspace_id: root.workspace_id.clone(),
            holder_agent_id: agent.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        })?;

    let (_, job, _) = host
        .begin_public_agent_deletion(&agent, false, "operator")
        .await?;
    settle_execution(db, &agent, child.incarnation, Utc::now())?;

    // Row 4: Inject write failures on every write stage in the handoff transaction.
    for trigger_event in [
        "UPDATE ON workspace_occupancies",
        "UPDATE ON execution_root_entries",
        "INSERT ON deletion_resources",
        "INSERT ON audit_events",
        "UPDATE OF handed_off_at ON deletion_handoffs",
    ] {
        db.connection()?.execute_batch(&format!(
            "CREATE TRIGGER inject_5602_fail BEFORE {trigger_event}
             BEGIN SELECT RAISE(ABORT, 'injected_5602_fault'); END;"
        ))?;
        let err = handoff::transfer_fixture(db, &job).expect_err(trigger_event);
        assert!(
            format!("{err:#}").contains("injected_5602_fault"),
            "{trigger_event}: {err:#}"
        );
        db.connection()?
            .execute_batch("DROP TRIGGER inject_5602_fail;")?;

        // Zero partial handoff: no deletion_resources, no audit, occupancy still active,
        // authorization still intact, handed_off_at still NULL, finalize rejected.
        assert!(db.deletion_resource_counts(&job.deletion_id)?.is_none());
        assert!(handoff_audit_payloads(db, &job.deletion_id).is_empty());
        assert!(db
            .execution_root_entries()
            .get("er-crash-wt")?
            .unwrap()
            .worktree
            .unwrap()
            .authorized_agent_ids
            .contains(&agent));
        let occ = db
            .workspace_occupancies()
            .latest_all()?
            .into_iter()
            .find(|o| o.occupancy_id == "occ-crash")
            .unwrap();
        assert!(occ.released_at.is_none());
        assert!(db.agent_deletions().finalize(&job).is_err());
    }

    // Pre-commit crash & restart: reopen host, verify clean re-verification & commit once.
    host.shutdown().await?;
    drop(host);
    let restarted1 =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    let db1 = restarted1.runtime_db();
    let resumed_job = db1.agent_deletions().latest_for_agent(&agent)?.unwrap();
    handoff::transfer_fixture(db1, &resumed_job)?;
    assert_eq!(
        handoff_audit_payloads(db1, &resumed_job.deletion_id).len(),
        1
    );
    assert_eq!(
        db1.deletion_resource_counts(&resumed_job.deletion_id)?
            .unwrap()
            .pending,
        1
    );

    // Post-commit crash & restart (handed_off_at IS NOT NULL, job still at Workspace):
    // Reopen host and run handoff::transfer again — must NOT duplicate resources or audit!
    restarted1.shutdown().await?;
    drop(restarted1);
    let restarted2 =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
    let db2 = restarted2.runtime_db();
    let post_commit_job = db2.agent_deletions().latest_for_agent(&agent)?.unwrap();
    handoff::transfer_fixture(db2, &post_commit_job)?;
    assert_eq!(
        handoff_audit_payloads(db2, &post_commit_job.deletion_id).len(),
        1,
        "post-commit recovery must not duplicate handoff audit"
    );
    assert_eq!(
        db2.deletion_resource_counts(&post_commit_job.deletion_id)?
            .unwrap()
            .pending,
        1,
        "post-commit recovery must not duplicate deletion_resources"
    );

    // Post-commit contradiction check: if handed_off_at is set AND a live active occupancy
    // contradicts it, recovery parks in NeedsAttention instead of silently continuing!
    // (Raw SQL simulates drift bypassing normal runtime admission fence.)
    let contradiction_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-contradiction".into(),
        execution_root_id: "er-crash-wt".into(),
        workspace_id: root.workspace_id.clone(),
        holder_agent_id: agent.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    db2.transaction(|tx| {
        tx.execute(
            "INSERT INTO workspace_occupancies
             (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, NULL, ?6)",
            rusqlite::params![
                contradiction_occ.occupancy_id,
                contradiction_occ.execution_root_id,
                contradiction_occ.workspace_id,
                contradiction_occ.holder_agent_id,
                contradiction_occ.acquired_at.to_rfc3339(),
                serde_json::to_string(&contradiction_occ)?,
            ],
        )?;
        Ok(())
    })?;
    let contradiction_err = handoff::transfer_fixture(db2, &post_commit_job)
        .expect_err("marker vs active occupancy contradiction must fail");
    assert!(
        crate::types::deletion_failure::is_ownership_unresolved(&contradiction_err),
        "{contradiction_err:#}"
    );
    // Clean up the injected contradiction row and test downstream phase failure:
    db2.transaction(|tx| {
        tx.execute(
            "DELETE FROM workspace_occupancies WHERE occupancy_id = 'occ-contradiction'",
            [],
        )?;
        Ok(())
    })?;

    // Subsequent phase failure after handoff (e.g. Home fails because of symlinked home):
    // identity MUST NOT report Completed and resources remain non-disposable!
    let mut home_fail_job = post_commit_job.clone();
    home_fail_job.phase = AgentDeletionPhase::Home;
    home_fail_job.status = AgentDeletionStatus::Pending;
    purge_private_history(db2, &agent, child.incarnation, Utc::now())?;
    db2.agent_deletions().update(&home_fail_job)?;
    let home_path = restarted2.agent_data_dir(&agent);
    if home_path.exists() {
        fs::remove_dir_all(&home_path)?;
    }
    if let Some(parent) = home_path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), &home_path)?;
    let _ = restarted2.execute_deletion_job(home_fail_job).await;
    let (id_after_home_fail, job_after_home_fail) =
        restarted2.operator_agent_deletion_status(&agent)?;
    assert_eq!(id_after_home_fail.status, AgentRegistryStatus::Deleting);
    let job_after_home_fail = job_after_home_fail.unwrap();
    assert_ne!(job_after_home_fail.status, AgentDeletionStatus::Completed);
    assert_eq!(job_after_home_fail.phase, AgentDeletionPhase::Home);
    assert!(job_after_home_fail.last_error.is_some());

    // Default query hides incomplete; explicit include_incomplete shows it read-only with disposal_allowed = false!
    assert!(restarted2.operator_deletion_resources(None)?.is_empty());
    let incomplete_rows =
        restarted2.operator_deletion_resources_filtered(&DeletionResourcesFilter {
            original: Some((&job_after_home_fail.deletion_id, child.incarnation)),
            include_incomplete: true,
            execution_root_id: Some("er-crash-wt"),
        })?;
    assert_eq!(incomplete_rows.len(), 1);
    assert!(!incomplete_rows[0].identity_completed);
    assert!(!incomplete_rows[0].disposal_allowed);
    assert!(!incomplete_rows[0].retryable);
    assert_eq!(incomplete_rows[0].identity_phase.as_deref(), Some("home"));
    assert!(incomplete_rows[0].identity_blocker.is_some());

    restarted2.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn same_name_reincarnation_and_disposal_hazard_guards() -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let dir = tempdir()?;
    let repo = init_temp_git_repo(dir.path());

    let child = retained_cleanup_fixture(&host, "hazard-5602");
    let agent = child.agent_id.clone();

    // 1. Dirty root for concurrent duplicate retry + version drift test
    let dirty_wt = dir.path().join("dirty-retry");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "dirty-retry-5602",
            dirty_wt.to_str().unwrap(),
        ],
    );
    let sentinel = dirty_wt.join("dirty.txt");
    fs::write(&sentinel, "dirty")?;
    let mut dirty_root = register_deletion_worktree_fixture(&host, &child, &repo, &dirty_wt);
    dirty_root.execution_root_id = "er-dirty-retry".into();
    db.execution_root_entries().upsert(&dirty_root)?;

    // 2. Same-path sibling active registration hazard
    let same_path_wt = dir.path().join("same-path");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "same-path-5602",
            same_path_wt.to_str().unwrap(),
        ],
    );
    let mut same_path_root =
        register_deletion_worktree_fixture(&host, &child, &repo, &same_path_wt);
    same_path_root.execution_root_id = "er-same-path-old".into();
    db.execution_root_entries().upsert(&same_path_root)?;

    // 3. Replacement checkout at same path hazard (on disk)
    let replaced_wt = dir.path().join("replaced");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "replaced-5602",
            replaced_wt.to_str().unwrap(),
        ],
    );
    let mut replaced_root = register_deletion_worktree_fixture(&host, &child, &repo, &replaced_wt);
    replaced_root.execution_root_id = "er-replaced".into();
    db.execution_root_entries().upsert(&replaced_root)?;

    // 4. Already-removed root (late cleanup -> resolved_elsewhere)
    let late_wt = dir.path().join("late-removed");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "late-removed-5602",
            late_wt.to_str().unwrap(),
        ],
    );
    let mut late_root = register_deletion_worktree_fixture(&host, &child, &repo, &late_wt);
    late_root.execution_root_id = "er-late".into();
    db.execution_root_entries().upsert(&late_root)?;

    // 5. Git-unknown after intent_at (two cases: still present -> removal_unconfirmed non-retryable;
    //    actually absent -> verified and settled as removed)
    let unknown_present_wt = dir.path().join("unknown-present");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "unknown-present-5602",
            unknown_present_wt.to_str().unwrap(),
        ],
    );
    let mut unknown_present_root =
        register_deletion_worktree_fixture(&host, &child, &repo, &unknown_present_wt);
    unknown_present_root.execution_root_id = "er-unknown-present".into();
    db.execution_root_entries().upsert(&unknown_present_root)?;

    let unknown_absent_wt = dir.path().join("unknown-absent");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "unknown-absent-5602",
            unknown_absent_wt.to_str().unwrap(),
        ],
    );
    let mut unknown_absent_root =
        register_deletion_worktree_fixture(&host, &child, &repo, &unknown_absent_wt);
    unknown_absent_root.execution_root_id = "er-unknown-absent".into();
    db.execution_root_entries().upsert(&unknown_absent_root)?;

    let (_, job1, _) = host
        .begin_public_agent_deletion(&agent, false, "operator")
        .await?;
    let del1 = job1.deletion_id.clone();
    settle_execution(db, &agent, child.incarnation, Utc::now())?;
    handoff::transfer_fixture(db, &job1)?;

    // Introduce hazards AFTER handoff, BEFORE completion & worker dispatch:
    // A. Register a new active sibling root pointing at `same_path_wt`
    let mut sibling_root = same_path_root.clone();
    sibling_root.execution_root_id = "er-same-path-new".into();
    sibling_root
        .worktree
        .as_mut()
        .unwrap()
        .registered_by_agent_id = Some("other-agent".into());
    sibling_root.worktree.as_mut().unwrap().authorized_agent_ids = vec!["other-agent".into()];
    db.execution_root_entries().upsert(&sibling_root)?;

    // B. Replace `replaced_wt` on disk with a brand-new checkout (new generation)
    git_in(
        &repo,
        &["worktree", "remove", replaced_wt.to_str().unwrap()],
    );
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            replaced_wt.to_str().unwrap(),
            "replaced-5602",
        ],
    );

    // C. Remove `late_wt` and archive its registration before worker runs
    git_in(&repo, &["worktree", "remove", late_wt.to_str().unwrap()]);
    db.execution_root_entries().mark_removed("er-late")?;

    // D. Simulate Git-unknown interrupted attempts with `intent_at IS NOT NULL`:
    //    - `er-unknown-present` still exists on disk (must NOT replay git remove!)
    //    - `er-unknown-absent` was actually removed by Git (verify absence -> settle removed!)
    git_in(
        &repo,
        &["worktree", "remove", unknown_absent_wt.to_str().unwrap()],
    );
    let now_s = Utc::now().to_rfc3339();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE deletion_resources
             SET status = 'checking', intent_at = ?1, attempt_id = execution_root_id,
                 checking_owner = 'prior-boot-epoch'
             WHERE deletion_id = ?2
               AND execution_root_id IN ('er-unknown-present', 'er-unknown-absent')",
            rusqlite::params![now_s, del1],
        )?;
        Ok(())
    })?;

    // Finalize incarnation 1 through the real coordinator path (updating host metadata)
    // and dispatch resource worker
    purge_private_history(db, &agent, child.incarnation, Utc::now())?;
    let mut fin_job = job1.clone();
    fin_job.phase = AgentDeletionPhase::Finalize;
    fin_job.status = AgentDeletionStatus::Pending;
    db.agent_deletions().update(&fin_job)?;
    host.execute_deletion_job(fin_job).await?;
    host.dispatch_deletion_resources(None);

    let settled = wait_for_settled_resources(&host, &del1, child.incarnation, 6).await;
    let by_root: std::collections::BTreeMap<_, _> = settled
        .iter()
        .map(|r| (r.execution_root_id.as_str(), r))
        .collect();

    assert_eq!(by_root["er-dirty-retry"].status, "retained");
    assert_eq!(by_root["er-dirty-retry"].reason.as_deref(), Some("dirty"));
    assert_eq!(by_root["er-same-path-old"].status, "retained");
    assert_eq!(
        by_root["er-same-path-old"].reason.as_deref(),
        Some("registration_changed")
    );
    assert!(
        same_path_wt.exists(),
        "same-path sibling checkout must not be deleted"
    );
    assert_eq!(by_root["er-replaced"].status, "retained");
    assert_eq!(
        by_root["er-replaced"].reason.as_deref(),
        Some("generation_unproven")
    );
    assert!(
        replaced_wt.exists(),
        "replacement checkout must not be deleted"
    );
    assert_eq!(by_root["er-late"].status, "resolved_elsewhere");
    assert_eq!(by_root["er-unknown-present"].status, "retained");
    assert_eq!(
        by_root["er-unknown-present"].reason.as_deref(),
        Some("removal_unconfirmed")
    );
    assert!(!by_root["er-unknown-present"].retryable);
    assert!(
        unknown_present_wt.exists(),
        "unknown Git outcome with checkout still present must NOT blindly replay remove"
    );
    assert_eq!(by_root["er-unknown-absent"].status, "removed");
    assert!(db
        .execution_root_entries()
        .get("er-unknown-absent")?
        .unwrap()
        .removed_at
        .is_some());

    // Retrying `er-unknown-present` (which has intent_at IS NOT NULL) MUST be rejected!
    assert!(
        !host.retry_deletion_resource(&holon_client::wire::RetryDeletionResource {
            deletion_id: del1.clone(),
            incarnation: child.incarnation,
            execution_root_id: "er-unknown-present".into(),
            expected_version: by_root["er-unknown-present"].version,
        })?
    );

    // Concurrent duplicate retries on `er-dirty-retry`: strictly ONE succeeds, stale version rejected!
    fs::remove_file(&sentinel)?;
    let dirty_ver = by_root["er-dirty-retry"].version;
    // Stale version fails
    assert!(
        !host.retry_deletion_resource(&holon_client::wire::RetryDeletionResource {
            deletion_id: del1.clone(),
            incarnation: child.incarnation,
            execution_root_id: "er-dirty-retry".into(),
            expected_version: dirty_ver.saturating_sub(1),
        })?
    );
    let h1 = host.clone();
    let h2 = host.clone();
    let req1 = holon_client::wire::RetryDeletionResource {
        deletion_id: del1.clone(),
        incarnation: child.incarnation,
        execution_root_id: "er-dirty-retry".into(),
        expected_version: dirty_ver,
    };
    let req2 = req1.clone();
    let (r1, r2) = tokio::join!(
        tokio::task::spawn_blocking(move || h1.retry_deletion_resource(&req1).unwrap()),
        tokio::task::spawn_blocking(move || h2.retry_deletion_resource(&req2).unwrap()),
    );
    let accepted_count = usize::from(r1.unwrap()) + usize::from(r2.unwrap());
    assert_eq!(
        accepted_count, 1,
        "concurrent duplicate retry must succeed at most once"
    );

    let after_retry = wait_for_settled_resources(&host, &del1, child.incarnation, 6).await;
    let dirty_after = after_retry
        .iter()
        .find(|r| r.execution_root_id == "er-dirty-retry")
        .unwrap();
    assert_eq!(dirty_after.status, "removed");
    assert!(!dirty_wt.exists());

    // === Same-name reincarnation isolation & post-reincarnation durability ===
    // Recreate `agent` (incarnation 2) via public agent creation
    let recreated = host
        .create_public_named_agent(&agent, None, None, None)
        .await?;
    assert_eq!(recreated.identity.incarnation, child.incarnation + 1);
    let inc2_state = db.agent_states().latest(&agent)?.unwrap();
    assert!(
        !inc2_state
            .attached_workspaces
            .contains(&dirty_root.workspace_id),
        "recreated incarnation must not inherit incarnation 1's attached repository workspace"
    );
    assert!(
        inc2_state
            .active_workspace_entry
            .as_ref()
            .is_none_or(|e| e.workspace_id != dirty_root.workspace_id),
        "recreated incarnation must not inherit incarnation 1's active worktree projection"
    );
    assert!(inc2_state.worktree_session.is_none());
    assert!(db
        .workspace_occupancies()
        .latest_all()?
        .iter()
        .all(|o| o.holder_agent_id != agent || o.released_at.is_some()));

    // Now delete incarnation 2 (replacing the row in `agent_deletion_jobs`!).
    let (_, job2, _) = host
        .begin_public_agent_deletion(&agent, false, "operator")
        .await?;
    assert_ne!(job2.deletion_id, del1);
    host.execute_deletion_job(job2).await?;

    // Even after incarnation 2 replaced `agent_deletion_jobs`, incarnation 1's durable
    // record and retained resources remain independently queryable without logs!
    let rec1 = host
        .operator_agent_deletion_record(&del1)?
        .expect("incarnation 1 durable record must survive reincarnation");
    assert_eq!(rec1.agent_id, agent);
    assert_eq!(rec1.incarnation, child.incarnation);
    assert_eq!(rec1.status, AgentDeletionStatus::Completed);
    assert_eq!(rec1.phase, AgentDeletionPhase::Finalize);
    assert_eq!(rec1.policy_version, Some(2));
    assert!(rec1.handed_off_at.is_some());
    assert!(rec1.resources.is_some());

    let res1 = host.operator_deletion_resources(Some((&del1, child.incarnation)))?;
    assert_eq!(res1.len(), 6);
    assert!(res1
        .iter()
        .all(|r| r.identity_completed && r.identity_status.as_deref() == Some("completed")));

    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn policy_migration_preserves_legacy_default_audits_success_and_rejects_invalid() -> Result<()>
{
    let (_home, host) = test_host();
    let db = host.runtime_db();

    // Helper: create a parked pre-handoff Workspace job with explicit policy_version (or unversioned)
    let seed_parked_job = |name: &str, policy_version: Option<u32>| {
        let host = host.clone();
        let name = name.to_owned();
        async move {
            let child = retained_cleanup_fixture(&host, &name);
            let db = host.runtime_db();
            let (_, mut job, _) = host
                .begin_public_agent_deletion(&child.agent_id, false, "operator")
                .await
                .unwrap();
            settle_execution(db, &child.agent_id, child.incarnation, Utc::now()).unwrap();
            job.phase = AgentDeletionPhase::Workspace;
            job.attempts = 3;
            job.park_for_attention(
                AgentDeletionFailureKind::TerminalInvariant,
                "legacy v1 workspace stop".into(),
                Utc::now(),
            );
            db.agent_deletions().update(&job).unwrap();
            db.transaction(|tx| {
                match policy_version {
                    Some(v) => {
                        tx.execute(
                            "UPDATE deletion_handoffs SET policy_version = ?1 WHERE deletion_id = ?2",
                            rusqlite::params![v, job.deletion_id],
                        )?;
                    }
                    None => {
                        tx.execute(
                            "DELETE FROM deletion_handoffs WHERE deletion_id = ?1",
                            [&job.deletion_id],
                        )?;
                    }
                }
                Ok(())
            })
            .unwrap();
            (child, job)
        }
    };

    // 1. Default preservation: parked v1 job stays parked & policy_version = 1 until operator acts.
    let (v1_child, v1_job) = seed_parked_job("mig-v1-ok", Some(1)).await;
    assert_eq!(
        db.agent_deletions().due_jobs(Utc::now(), 10)?.len(),
        0,
        "parked legacy v1 job must not auto-unpark"
    );

    // 2. Read-only preflight succeeds with confirmation_token and performs zero writes.
    let preflight = host
        .preflight_deletion_policy_migration(
            &v1_child.agent_id,
            v1_child.incarnation,
            &v1_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(preflight.eligible, "{preflight:?}");
    assert_eq!(preflight.current_policy_version, Some(1));
    assert_eq!(preflight.target_policy_version, 2);
    assert!(!preflight.handed_off);
    let token = preflight.confirmation_token.clone().unwrap();
    // Confirm preflight did not mutate job or policy_version
    let (_, still_parked) = host.operator_agent_deletion_status(&v1_child.agent_id)?;
    assert_eq!(
        still_parked.unwrap().status,
        AgentDeletionStatus::NeedsAttention
    );

    // 3. Confirmed migration succeeds, records operator/reason/old+new policy, keeps phase=Workspace
    //    and preserves attempts, and is idempotent on identical replay!
    let decision = AgentDeletionResolution::MigrateHandoffPolicy {
        incarnation: v1_child.incarnation,
        deletion_id: v1_job.deletion_id.clone(),
        expected_from_policy_version: 1,
        target_policy_version: 2,
        reason: "adopt decoupled plan A policy".into(),
        confirmation_token: token.clone(),
    };
    let (_, migrated_job, _) = host
        .resolve_agent_deletion(&v1_child.agent_id, decision.clone(), "op-alice")
        .await?;
    assert_eq!(migrated_job.status, AgentDeletionStatus::Pending);
    assert_eq!(migrated_job.phase, AgentDeletionPhase::Workspace);
    assert_eq!(migrated_job.attempts, 3, "attempts preserved");
    assert!(migrated_job.policy_migration.is_some());

    // Idempotent replay returns same state without error
    let (_, replayed_job, _) = host
        .resolve_agent_deletion(&v1_child.agent_id, decision, "op-alice")
        .await?;
    assert_eq!(replayed_job.deletion_id, migrated_job.deletion_id);

    // Verify durable audit event `agent_deletion_policy_migrated`
    let mig_audits: Vec<serde_json::Value> = db
        .audit_events()
        .recent(None, 200)?
        .into_iter()
        .filter(|event| {
            event.kind == "agent_deletion_policy_migrated"
                && event.data["deletion_id"].as_str() == Some(v1_job.deletion_id.as_str())
        })
        .map(|event| event.data)
        .collect();
    assert_eq!(mig_audits.len(), 1);
    assert_eq!(mig_audits[0]["operator"], "op-alice");
    assert_eq!(mig_audits[0]["reason"], "adopt decoupled plan A policy");
    assert_eq!(mig_audits[0]["from_policy_version"], 1);
    assert_eq!(mig_audits[0]["to_policy_version"], 2);

    // Execute migrated job -> runs Workspace under v2, completes cleanly, record shows migration!
    host.execute_deletion_job(migrated_job).await?;
    let rec = host
        .operator_agent_deletion_record(&v1_job.deletion_id)?
        .unwrap();
    assert_eq!(rec.status, AgentDeletionStatus::Completed);
    assert_eq!(rec.policy_version, Some(2));
    let mig_summary = rec.policy_migration.expect("durable migration summary");
    assert_eq!(mig_summary.from_policy_version, 1);
    assert_eq!(mig_summary.to_policy_version, 2);
    assert_eq!(mig_summary.migrated_by, "op-alice");
    assert_eq!(mig_summary.reason, "adopt decoupled plan A policy");

    // 4. Reject unversioned job (no deletion_handoffs row)
    let (unver_child, unver_job) = seed_parked_job("mig-unver", None).await;
    let unver_pf = host
        .preflight_deletion_policy_migration(
            &unver_child.agent_id,
            unver_child.incarnation,
            &unver_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(!unver_pf.eligible);
    assert_eq!(unver_pf.reason_code, "unversioned_policy");
    assert!(host
        .resolve_agent_deletion(
            &unver_child.agent_id,
            AgentDeletionResolution::MigrateHandoffPolicy {
                incarnation: unver_child.incarnation,
                deletion_id: unver_job.deletion_id.clone(),
                expected_from_policy_version: 1,
                target_policy_version: 2,
                reason: "try unversioned".into(),
                confirmation_token: "fake".into(),
            },
            "op-alice",
        )
        .await
        .is_err());

    // 5. Reject already handed-off job
    let (handed_child, handed_job) = seed_parked_job("mig-handed", Some(1)).await;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE deletion_handoffs SET handed_off_at = ?2 WHERE deletion_id = ?1",
            rusqlite::params![handed_job.deletion_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })?;
    let handed_pf = host
        .preflight_deletion_policy_migration(
            &handed_child.agent_id,
            handed_child.incarnation,
            &handed_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(!handed_pf.eligible);
    assert_eq!(handed_pf.reason_code, "already_handed_off");

    // 6. Reject missing evidence (missing settlement proof)
    let (missing_child, missing_job) = seed_parked_job("mig-no-proof", Some(1)).await;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM runtime_metadata WHERE key = ?1",
            [format!("agent_deletion_cleanup:{}", missing_child.agent_id)],
        )?;
        Ok(())
    })?;
    let missing_pf = host
        .preflight_deletion_policy_migration(
            &missing_child.agent_id,
            missing_child.incarnation,
            &missing_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(!missing_pf.eligible);
    assert_eq!(missing_pf.reason_code, "missing_settlement_evidence");

    // 7. Reject post-preflight evidence drift (concurrent change between preflight and submit)
    let (drift_child, drift_job) = seed_parked_job("mig-drift", Some(1)).await;
    let drift_pf = host
        .preflight_deletion_policy_migration(
            &drift_child.agent_id,
            drift_child.incarnation,
            &drift_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(drift_pf.eligible);
    let stale_token = drift_pf.confirmation_token.unwrap();
    // Mutate occupancy evidence after preflight (raw SQL simulates external/concurrent drift)
    let drift_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-post-preflight".into(),
        execution_root_id: "er-post-preflight".into(),
        workspace_id: "ws-drift".into(),
        holder_agent_id: drift_child.agent_id.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO workspace_occupancies
             (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, NULL, ?6)",
            rusqlite::params![
                drift_occ.occupancy_id,
                drift_occ.execution_root_id,
                drift_occ.workspace_id,
                drift_occ.holder_agent_id,
                drift_occ.acquired_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                serde_json::to_string(&drift_occ)?,
            ],
        )?;
        Ok(())
    })?;
    let drift_err = host
        .resolve_agent_deletion(
            &drift_child.agent_id,
            AgentDeletionResolution::MigrateHandoffPolicy {
                incarnation: drift_child.incarnation,
                deletion_id: drift_job.deletion_id.clone(),
                expected_from_policy_version: 1,
                target_policy_version: 2,
                reason: "drifted".into(),
                confirmation_token: stale_token,
            },
            "op-alice",
        )
        .await
        .expect_err("post-preflight evidence drift must reject migration");
    assert!(
        format!("{drift_err:#}").contains("migration_evidence_changed"),
        "{drift_err:#}"
    );
    let policy_after_drift: u32 = db.with_read(|conn| {
        Ok(conn.query_row(
            "SELECT policy_version FROM deletion_handoffs WHERE deletion_id = ?1",
            [&drift_job.deletion_id],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(
        policy_after_drift, 1,
        "rejected migration must leave policy_version untouched"
    );

    // 8. Reject bypass of #5597 independent reverify-workspace flow
    let (r5597_child, mut r5597_job) = seed_parked_job("mig-5597-bypass", Some(1)).await;
    let acquired = chrono::DateTime::parse_from_rfc3339("2026-12-18T19:40:55.973Z")
        .unwrap()
        .with_timezone(&Utc);
    let released = chrono::DateTime::parse_from_rfc3339("2026-12-18T20:04:31.082354443Z")
        .unwrap()
        .with_timezone(&Utc);
    let occ_5597 = WorkspaceOccupancyRecord {
        occupancy_id: "occ-5597-legacy".into(),
        execution_root_id: format!("canonical_root:agent_home:{}", r5597_child.agent_id),
        workspace_id: format!("agent_home:{}", r5597_child.agent_id),
        holder_agent_id: r5597_child.agent_id.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: acquired,
        released_at: Some(released),
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO workspace_occupancies
             (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, ?6, ?7)",
            rusqlite::params![
                occ_5597.occupancy_id,
                occ_5597.execution_root_id,
                occ_5597.workspace_id,
                occ_5597.holder_agent_id,
                "2026-12-18T19:40:55.973Z",
                released.to_rfc3339(),
                serde_json::to_string(&occ_5597)?,
            ],
        )?;
        Ok(())
    })?;
    r5597_job.failure_kind = Some(AgentDeletionFailureKind::RetryBudgetExhausted);
    r5597_job.required_input = Some(AgentDeletionRequiredInput::AbandonDecision);
    r5597_job.last_error =
        Some("deletion phase Workspace failed: inconsistent workspace occupancy".into());
    db.agent_deletions().update(&r5597_job)?;
    let pf_5597 = host
        .preflight_deletion_policy_migration(
            &r5597_child.agent_id,
            r5597_child.incarnation,
            &r5597_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(!pf_5597.eligible);
    assert_eq!(pf_5597.reason_code, "use_reverify_workspace_5597");

    // 9. Drift between migration submit and worker execution parks in
    //    `policy_migration_evidence_changed`, invalidates the receipt, and allows
    //    clean re-preflight + re-submit against the fresh evidence digest!
    let (wdrift_child, wdrift_job) = seed_parked_job("mig-worker-drift", Some(1)).await;
    let wdrift_pf1 = host
        .preflight_deletion_policy_migration(
            &wdrift_child.agent_id,
            wdrift_child.incarnation,
            &wdrift_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(wdrift_pf1.eligible);
    let (_, wdrift_pending, _) = host
        .resolve_agent_deletion(
            &wdrift_child.agent_id,
            AgentDeletionResolution::MigrateHandoffPolicy {
                incarnation: wdrift_child.incarnation,
                deletion_id: wdrift_job.deletion_id.clone(),
                expected_from_policy_version: 1,
                target_policy_version: 2,
                reason: "initial migration before drift".into(),
                confirmation_token: wdrift_pf1.confirmation_token.unwrap(),
            },
            "op-bob",
        )
        .await?;
    // Inject occupancy drift AFTER migration submit, BEFORE worker executes Workspace.
    let wdrift_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-worker-drift".into(),
        execution_root_id: "er-worker-drift".into(),
        workspace_id: "ws-wdrift".into(),
        holder_agent_id: wdrift_child.agent_id.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO workspace_occupancies
             (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, NULL, ?6)",
            rusqlite::params![
                wdrift_occ.occupancy_id,
                wdrift_occ.execution_root_id,
                wdrift_occ.workspace_id,
                wdrift_occ.holder_agent_id,
                wdrift_occ
                    .acquired_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                serde_json::to_string(&wdrift_occ)?,
            ],
        )?;
        Ok(())
    })?;
    let _ = host.execute_deletion_job(wdrift_pending).await;
    let (_, reparked) = host.operator_agent_deletion_status(&wdrift_child.agent_id)?;
    let reparked = reparked.unwrap();
    assert_eq!(reparked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        reparked.workspace_conflict.as_ref().unwrap().conflict_type,
        "policy_migration_evidence_changed"
    );
    assert!(reparked
        .policy_migration
        .as_ref()
        .unwrap()
        .invalidated_at
        .is_some());

    // Re-preflight succeeds on the drift re-parked job and produces a fresh token!
    let wdrift_pf2 = host
        .preflight_deletion_policy_migration(
            &wdrift_child.agent_id,
            wdrift_child.incarnation,
            &wdrift_job.deletion_id,
            Some(2),
        )
        .await?;
    assert!(wdrift_pf2.eligible, "{wdrift_pf2:?}");
    let (_, wdrift_resumed, _) = host
        .resolve_agent_deletion(
            &wdrift_child.agent_id,
            AgentDeletionResolution::MigrateHandoffPolicy {
                incarnation: wdrift_child.incarnation,
                deletion_id: wdrift_job.deletion_id.clone(),
                expected_from_policy_version: 2,
                target_policy_version: 2,
                reason: "re-confirm after inspecting drift".into(),
                confirmation_token: wdrift_pf2.confirmation_token.unwrap(),
            },
            "op-bob",
        )
        .await?;
    host.execute_deletion_job(wdrift_resumed).await?;
    let (wdrift_final_id, wdrift_final_job) =
        host.operator_agent_deletion_status(&wdrift_child.agent_id)?;
    assert_eq!(wdrift_final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(
        wdrift_final_job.unwrap().status,
        AgentDeletionStatus::Completed
    );

    host.shutdown().await?;
    Ok(())
}

fn synthetic_git_output(exit_code: i32, stderr: &str) -> std::process::Output {
    #[cfg(unix)]
    let status = {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(exit_code << 8)
    };
    #[cfg(windows)]
    let status = {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(exit_code as u32)
    };
    std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

#[tokio::test]
async fn worktree_remove_outcomes_distinguish_intact_refusal_from_unconfirmed_removal() -> Result<()>
{
    use crate::deletion::resources::install_worktree_remove_test_hook;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let dir = tempdir()?;
    let repo = init_temp_git_repo(dir.path());
    fs::write(repo.join("tracked.txt"), "keep")?;
    git_in(&repo, &["add", "tracked.txt"]);
    git_in(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "seed tracked artifact",
        ],
    );

    let child = retained_cleanup_fixture(&host, "remove-outcomes-5602");
    let make_root = |id: &str, branch: &str| -> Result<(PathBuf, ExecutionRootEntry)> {
        let wt = dir.path().join(branch);
        git_in(
            &repo,
            &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
        );
        let mut root = register_deletion_worktree_fixture(&host, &child, &repo, &wt);
        root.execution_root_id = id.to_owned();
        db.execution_root_entries().upsert(&root)?;
        Ok((wt, root))
    };

    let (intact_wt, intact_root) = make_root("er-intact-refusal", "wt-intact-refusal")?;
    let (exit0_wt, exit0_root) = make_root("er-exit0-unremoved", "wt-exit0-unremoved")?;
    let (partial_wt, partial_root) = make_root("er-partial-mutation", "wt-partial-mutation")?;
    let (timeout_wt, timeout_root) = make_root("er-timeout-unknown", "wt-timeout-unknown")?;
    #[cfg(unix)]
    let (signal_wt, signal_root) = make_root("er-signal-killed", "wt-signal-killed")?;
    let (removed_err_wt, removed_err_root) =
        make_root("er-nonzero-after-remove", "wt-nonzero-after-remove")?;

    let _g_intact =
        install_worktree_remove_test_hook(intact_root.filesystem_path.clone(), |_anchor, _path| {
            Ok(synthetic_git_output(
                128,
                "fatal: working trees containing submodules cannot be moved or removed\n",
            ))
        });
    let _g_exit0 =
        install_worktree_remove_test_hook(exit0_root.filesystem_path.clone(), |_anchor, _path| {
            // Simulate `git worktree remove` returning exit 0 without actually
            // removing the directory or Git worktree administrative metadata.
            Ok(synthetic_git_output(0, ""))
        });
    let partial_tracked = partial_wt.join("tracked.txt");
    let _g_partial = install_worktree_remove_test_hook(
        partial_root.filesystem_path.clone(),
        move |_anchor, _path| {
            // Partial removal mutates the checkout before exiting non-zero.
            fs::remove_file(&partial_tracked)?;
            Ok(synthetic_git_output(1, "fatal: failed mid-removal\n"))
        },
    );
    let _g_timeout = install_worktree_remove_test_hook(
        timeout_root.filesystem_path.clone(),
        |_anchor, _path| Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()),
    );
    #[cfg(unix)]
    let _g_signal =
        install_worktree_remove_test_hook(signal_root.filesystem_path.clone(), |_anchor, _path| {
            use std::os::unix::process::ExitStatusExt;
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(9),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        });
    let _g_removed_err = install_worktree_remove_test_hook(
        removed_err_root.filesystem_path.clone(),
        |anchor, path| {
            let real = crate::runtime::worktree_evidence::run_git(
                anchor,
                &["worktree", "remove", "--", path],
            )?;
            assert!(real.status.success());
            Ok(synthetic_git_output(1, "error after removal completed\n"))
        },
    );

    let (_, job, _) = host
        .begin_public_agent_deletion(&child.agent_id, false, "operator")
        .await?;
    let deletion_id = job.deletion_id.clone();
    host.execute_deletion_job(job).await?;

    let expected_roots = if cfg!(unix) { 6 } else { 5 };
    let settled =
        wait_for_settled_resources(&host, &deletion_id, child.incarnation, expected_roots).await;
    let by_root: std::collections::BTreeMap<_, _> = settled
        .iter()
        .map(|r| (r.execution_root_id.as_str(), r))
        .collect();

    let intent_is_set = |root_id: &str| -> Result<bool> {
        db.with_read(|conn| {
            Ok(conn.query_row(
                "SELECT intent_at IS NOT NULL FROM deletion_resources
                 WHERE deletion_id = ?1 AND incarnation = ?2 AND execution_root_id = ?3",
                rusqlite::params![deletion_id, child.incarnation, root_id],
                |r| r.get::<_, bool>(0),
            )?)
        })
    };

    // 1. Synchronous refusal with verified intact checkout settles as retryable
    //    `git_failed` and rolls back `intent_at`.
    let intact = by_root["er-intact-refusal"];
    assert_eq!(intact.status, "retained");
    assert_eq!(intact.reason.as_deref(), Some("git_failed"));
    assert_eq!(
        intact.evidence_basis.as_deref(),
        Some("git_removal_refused_checkout_verified_intact")
    );
    assert!(intact.retryable);
    assert!(intact.disposal_allowed);
    assert!(!intent_is_set("er-intact-refusal")?);
    assert_eq!(fs::read_to_string(intact_wt.join("tracked.txt"))?, "keep");

    // 2. Exit 0 without double-absence settles as non-retryable `removal_unconfirmed`
    //    and keeps `intent_at` fenced.
    let exit0 = by_root["er-exit0-unremoved"];
    assert_eq!(exit0.status, "retained");
    assert_eq!(exit0.reason.as_deref(), Some("removal_unconfirmed"));
    assert_eq!(
        exit0.evidence_basis.as_deref(),
        Some("git_removal_outcome_unconfirmed_manual_verification_required")
    );
    assert!(!exit0.retryable);
    assert!(!exit0.disposal_allowed);
    assert!(intent_is_set("er-exit0-unremoved")?);
    assert_eq!(fs::read_to_string(exit0_wt.join("tracked.txt"))?, "keep");

    // 3. Non-zero exit after partial checkout mutation fails post-refusal
    //    cleanliness verification, keeps `intent_at`, and settles as `removal_unconfirmed`.
    let partial = by_root["er-partial-mutation"];
    assert_eq!(partial.status, "retained");
    assert_eq!(partial.reason.as_deref(), Some("removal_unconfirmed"));
    assert!(!partial.retryable);
    assert!(!partial.disposal_allowed);
    assert!(intent_is_set("er-partial-mutation")?);
    assert!(partial_wt.exists());

    // 4. Process timeout/error (or signal termination without an exit code)
    //    leaves outcome unknown, keeps `intent_at`, and settles as non-retryable
    //    `removal_unconfirmed` even when files remain.
    let timed_out = by_root["er-timeout-unknown"];
    assert_eq!(timed_out.status, "retained");
    assert_eq!(timed_out.reason.as_deref(), Some("removal_unconfirmed"));
    assert!(!timed_out.retryable);
    assert!(!timed_out.disposal_allowed);
    assert!(intent_is_set("er-timeout-unknown")?);
    assert_eq!(fs::read_to_string(timeout_wt.join("tracked.txt"))?, "keep");

    #[cfg(unix)]
    {
        let signal_killed = by_root["er-signal-killed"];
        assert_eq!(signal_killed.status, "retained");
        assert_eq!(signal_killed.reason.as_deref(), Some("removal_unconfirmed"));
        assert!(!signal_killed.retryable);
        assert!(!signal_killed.disposal_allowed);
        assert!(intent_is_set("er-signal-killed")?);
        assert_eq!(fs::read_to_string(signal_wt.join("tracked.txt"))?, "keep");
        assert!(
            !host.retry_deletion_resource(&holon_client::wire::RetryDeletionResource {
                deletion_id: deletion_id.clone(),
                incarnation: child.incarnation,
                execution_root_id: "er-signal-killed".into(),
                expected_version: signal_killed.version,
            })?
        );
    }

    // 5. Non-zero exit after actual double-absent removal reconciles to `removed`.
    let removed_err = by_root["er-nonzero-after-remove"];
    assert_eq!(removed_err.status, "removed");
    assert_eq!(removed_err.reason, None);
    assert!(!removed_err_wt.exists());
    assert!(db
        .execution_root_entries()
        .get("er-nonzero-after-remove")?
        .unwrap()
        .removed_at
        .is_some());

    // All three `removal_unconfirmed` roots must reject explicit retry.
    for unconfirmed_id in [
        "er-exit0-unremoved",
        "er-partial-mutation",
        "er-timeout-unknown",
    ] {
        assert!(
            !host.retry_deletion_resource(&holon_client::wire::RetryDeletionResource {
                deletion_id: deletion_id.clone(),
                incarnation: child.incarnation,
                execution_root_id: unconfirmed_id.into(),
                expected_version: by_root[unconfirmed_id].version,
            })?,
            "{unconfirmed_id} must reject retry when intent_at is fenced"
        );
    }

    // Once the refusal condition is cleared (one-shot hook consumed), explicit
    // operator retry on `er-intact-refusal` succeeds and archives the worktree.
    assert!(
        host.retry_deletion_resource(&holon_client::wire::RetryDeletionResource {
            deletion_id: deletion_id.clone(),
            incarnation: child.incarnation,
            execution_root_id: "er-intact-refusal".into(),
            expected_version: intact.version,
        })?
    );
    let after_retry =
        wait_for_settled_resources(&host, &deletion_id, child.incarnation, expected_roots).await;
    let retried_intact = after_retry
        .iter()
        .find(|r| r.execution_root_id == "er-intact-refusal")
        .unwrap();
    assert_eq!(retried_intact.status, "removed");
    assert!(!intact_wt.exists());
    assert!(db
        .execution_root_entries()
        .get("er-intact-refusal")?
        .unwrap()
        .removed_at
        .is_some());

    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn handoff_retains_missing_dir_and_multi_candidate_paths_and_separately_reports_outcomes(
) -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let dir = tempdir()?;
    let repo = init_temp_git_repo(dir.path());

    let child = retained_cleanup_fixture(&host, "outcomes-5843");
    let agent = child.agent_id.clone();
    let peer = retained_cleanup_fixture(&host, "peer-5843");

    // 1. Directory-missing owned worktree: directory manually removed from disk
    //    (still listed by Git), must be retained as `path_missing` without claiming by path.
    let missing_wt = dir.path().join("missing-dir-wt");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "missing-dir-5843",
            missing_wt.to_str().unwrap(),
        ],
    );
    let mut missing_root = register_deletion_worktree_fixture(&host, &child, &repo, &missing_wt);
    missing_root.execution_root_id = "er-missing-dir".into();
    db.execution_root_entries().upsert(&missing_root)?;
    fs::remove_dir_all(&missing_wt)?;
    assert!(!missing_wt.exists());

    // 2. Multi-candidate same-path active registrations: TWO active roots point
    //    to the exact same checkout directory. Neither may be claimed by path or removed!
    let multi_wt = dir.path().join("multi-cand-wt");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "multi-cand-5843",
            multi_wt.to_str().unwrap(),
        ],
    );
    let multi_sentinel = multi_wt.join("keep-multi.txt");
    fs::write(&multi_sentinel, "do-not-delete")?;
    let mut multi_root_a = register_deletion_worktree_fixture(&host, &child, &repo, &multi_wt);
    multi_root_a.execution_root_id = "er-multi-cand-a".into();
    db.execution_root_entries().upsert(&multi_root_a)?;
    let mut multi_root_b = multi_root_a.clone();
    multi_root_b.execution_root_id = "er-multi-cand-b".into();
    multi_root_b
        .worktree
        .as_mut()
        .unwrap()
        .registered_by_agent_id = Some(peer.agent_id.clone());
    multi_root_b.worktree.as_mut().unwrap().authorized_agent_ids = vec![peer.agent_id.clone()];
    db.execution_root_entries().upsert(&multi_root_b)?;

    // 3. Clean owned worktree -> physically removed post-completion (`removed`).
    let clean_wt = dir.path().join("clean-remove-wt");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "clean-remove-5843",
            clean_wt.to_str().unwrap(),
        ],
    );
    let mut clean_root = register_deletion_worktree_fixture(&host, &child, &repo, &clean_wt);
    clean_root.execution_root_id = "er-clean-remove".into();
    db.execution_root_entries().upsert(&clean_root)?;

    // 4. Worktree archived externally after handoff -> reported separately as
    //    `resolved_elsewhere` (registry archival, NOT physical removal by deletion worker).
    let archived_wt = dir.path().join("archived-elsewhere-wt");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "archived-elsewhere-5843",
            archived_wt.to_str().unwrap(),
        ],
    );
    let mut archived_root = register_deletion_worktree_fixture(&host, &child, &repo, &archived_wt);
    archived_root.execution_root_id = "er-archived-elsewhere".into();
    db.execution_root_entries().upsert(&archived_root)?;

    let (_, job, _) = host
        .begin_public_agent_deletion(&agent, false, "operator")
        .await?;
    let deletion_id = job.deletion_id.clone();
    settle_execution(db, &agent, child.incarnation, Utc::now())?;
    handoff::transfer_fixture(db, &job)?;

    // Immediately after handoff (before completion/disposal):
    // - target's authorization is revoked from all roots (while peer on multi_root_b stays intact)
    // - multi-candidate root `er-multi-cand-a` is ALREADY recorded `retained` without claiming path!
    assert!(!db
        .execution_root_entries()
        .get("er-multi-cand-a")?
        .unwrap()
        .worktree
        .unwrap()
        .authorized_agent_ids
        .contains(&agent));
    assert!(db
        .execution_root_entries()
        .get("er-multi-cand-b")?
        .unwrap()
        .worktree
        .unwrap()
        .authorized_agent_ids
        .contains(&peer.agent_id));
    let pre_completion = host.operator_deletion_resources_filtered(&DeletionResourcesFilter {
        original: Some((&deletion_id, child.incarnation)),
        include_incomplete: true,
        execution_root_id: Some("er-multi-cand-a"),
    })?;
    assert_eq!(pre_completion.len(), 1);
    assert_eq!(pre_completion[0].status, "retained");
    assert_eq!(
        pre_completion[0].reason.as_deref(),
        Some("registration_changed")
    );
    assert_eq!(
        pre_completion[0].evidence_basis.as_deref(),
        Some("multiple_candidate_registrations_for_path")
    );
    assert!(!pre_completion[0].retryable);
    assert!(!pre_completion[0].disposal_allowed);

    // Externally remove & archive `er-archived-elsewhere` before completion dispatches disposal.
    git_in(
        &repo,
        &["worktree", "remove", archived_wt.to_str().unwrap()],
    );
    db.execution_root_entries()
        .mark_removed("er-archived-elsewhere")?;

    // Complete identity deletion.
    purge_private_history(db, &agent, child.incarnation, Utc::now())?;
    let mut fin_job = job.clone();
    fin_job.phase = AgentDeletionPhase::Finalize;
    fin_job.status = AgentDeletionStatus::Pending;
    db.agent_deletions().update(&fin_job)?;
    host.execute_deletion_job(fin_job).await?;

    let settled = wait_for_settled_resources(&host, &deletion_id, child.incarnation, 4).await;
    let by_root: std::collections::BTreeMap<&str, &holon_client::wire::DeletionResource> = settled
        .iter()
        .map(|r| (r.execution_root_id.as_str(), r))
        .collect();

    // 1) Directory missing -> retained (`path_missing`), non-retryable, never archived as removed.
    assert_eq!(by_root["er-missing-dir"].status, "retained");
    assert_eq!(
        by_root["er-missing-dir"].reason.as_deref(),
        Some("path_missing")
    );
    assert!(!by_root["er-missing-dir"].retryable);
    assert!(db
        .execution_root_entries()
        .get("er-missing-dir")?
        .unwrap()
        .removed_at
        .is_none());

    // 2) Multi-candidate path -> retained (`registration_changed`), checkout & sentinel intact!
    assert_eq!(by_root["er-multi-cand-a"].status, "retained");
    assert_eq!(
        by_root["er-multi-cand-a"].reason.as_deref(),
        Some("registration_changed")
    );
    assert!(!by_root["er-multi-cand-a"].retryable);
    assert!(multi_sentinel.exists());

    // 3) Registry archival elsewhere -> reported separately as `resolved_elsewhere`.
    assert_eq!(
        by_root["er-archived-elsewhere"].status,
        "resolved_elsewhere"
    );

    // 4) Proven physical removal -> reported separately as `removed`.
    assert_eq!(by_root["er-clean-remove"].status, "removed");
    assert!(!clean_wt.exists());

    // Aggregate counts separately report retained=2, resolved_elsewhere=1, removed=1.
    let counts = db.deletion_resource_counts(&deletion_id)?.unwrap();
    assert_eq!(counts.retained, 2);
    assert_eq!(counts.resolved_elsewhere, 1);
    assert_eq!(counts.removed, 1);
    assert!(counts.operator_required);

    // Completed identity MUST NOT be reopened by leftover retained resources.
    let (final_id, final_job) = host.operator_agent_deletion_status(&agent)?;
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);

    host.shutdown().await?;
    Ok(())
}
