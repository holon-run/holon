use super::*;
use crate::host::PublicAgentError;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::{
    ActiveWorkspaceEntry, AgentDeletionFailureKind, AgentDeletionJob, AgentDeletionMode,
    AgentDeletionPhase, AgentDeletionRequiredInput, AgentDeletionResolution, AgentDeletionStatus,
    AgentLifecycleHint, AgentRegistryStatus, ExecutionRootEntry, QueueEntryRecord,
    QueueEntryStatus, TaskKind, TaskRecord, TaskStatus, WorkspaceOccupancyRecord,
    WorkspaceReconcileOutcome, WorktreeSession,
};
use std::path::Path;

fn git(path: &Path, args: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

struct UnversionedMissingFixture {
    _home: tempfile::TempDir,
    git_dir: tempfile::TempDir,
    host: RuntimeHost,
    repo: PathBuf,
    checkout: PathBuf,
    identity: AgentIdentityRecord,
    root: ExecutionRootEntry,
    job: AgentDeletionJob,
}

impl UnversionedMissingFixture {
    async fn new(agent_id: &str, attach_projection: bool) -> Self {
        let (_home, host) = test_host();
        let identity = retained_cleanup_fixture(&host, agent_id);
        let db = host.runtime_db();
        let git_dir = tempdir().unwrap();
        let repo = git_dir.path().join("repo");
        let checkout = git_dir.path().join("checkout");
        git(git_dir.path(), &["init", "-q", "-b", "main", "repo"]);
        git(&repo, &["commit", "--allow-empty", "-q", "-m", "base"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature-unversioned",
                checkout.to_str().unwrap(),
            ],
        );

        let root = register_deletion_worktree_fixture(&host, &identity, &repo, &checkout);
        db.execution_root_entries().upsert(&root).unwrap();

        let occupancy = WorkspaceOccupancyRecord {
            occupancy_id: format!("occ-{agent_id}"),
            execution_root_id: root.execution_root_id.clone(),
            workspace_id: root.workspace_id.clone(),
            holder_agent_id: identity.agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: root.created_at,
            released_at: None,
        };
        db.workspace_occupancies().upsert(&occupancy).unwrap();

        if attach_projection {
            let mut state = db
                .agent_states()
                .latest(&identity.agent_id)
                .unwrap()
                .unwrap();
            state.attached_workspaces = vec![root.workspace_id.clone()];
            let repo_canon = repo.canonicalize().unwrap();
            state.active_workspace_entry = Some(ActiveWorkspaceEntry {
                workspace_id: root.workspace_id.clone(),
                workspace_anchor: repo_canon.clone(),
                execution_root_id: root.execution_root_id.clone(),
                execution_root: root.filesystem_path.clone(),
                projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                access_mode: WorkspaceAccessMode::ExclusiveWrite,
                cwd: root.filesystem_path.clone(),
                occupancy_id: Some(occupancy.occupancy_id.clone()),
                projection_metadata: None,
            });
            state.worktree_session = Some(WorktreeSession {
                original_cwd: repo_canon,
                original_branch: "main".into(),
                worktree_path: root.filesystem_path.clone(),
                worktree_branch: "feature-unversioned".into(),
            });
            db.agent_states().upsert_for_fixture(&state).unwrap();
        }

        // Externally remove the worktree from Git and disk without recording removal_intent.
        git(&repo, &["worktree", "remove", checkout.to_str().unwrap()]);
        assert!(!checkout.exists());

        let (_, initial, created) = host
            .begin_public_agent_deletion(&identity.agent_id, false, "operator")
            .await
            .unwrap();
        assert!(created);
        // Simulate legacy unversioned deletion job (no `deletion_handoffs` row).
        super::use_legacy_deletion_policy(&host, &initial.deletion_id);

        let err = host
            .execute_deletion_job(initial.clone())
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("missing worktree without a verified removal intent"),
            "unexpected initial stop error: {err:#}"
        );

        let identity = host
            .agent_identity_record(&identity.agent_id)
            .unwrap()
            .unwrap();
        let job = db
            .agent_deletions()
            .latest_for_agent(&identity.agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(identity.status, AgentRegistryStatus::Deleting);
        assert_eq!(job.deletion_id, initial.deletion_id);
        assert_eq!(job.mode, AgentDeletionMode::Delete);
        assert_eq!(job.phase, AgentDeletionPhase::Workspace);
        assert_eq!(job.status, AgentDeletionStatus::NeedsAttention);
        assert_eq!(
            job.failure_kind,
            Some(AgentDeletionFailureKind::TerminalInvariant)
        );
        assert_eq!(
            job.required_input,
            Some(AgentDeletionRequiredInput::OwnershipResolution)
        );

        Self {
            _home,
            git_dir,
            host,
            repo: repo.canonicalize().unwrap(),
            checkout,
            identity,
            root,
            job,
        }
    }

    fn reverify_decision(&self) -> AgentDeletionResolution {
        AgentDeletionResolution::ReverifyWorkspace {
            incarnation: self.identity.incarnation,
            deletion_id: self.job.deletion_id.clone(),
        }
    }

    async fn assert_reverify_rejected(
        &self,
        decision: AgentDeletionResolution,
        expected_substr: &str,
    ) {
        let db = self.host.runtime_db();
        let before_job = db
            .agent_deletions()
            .latest_for_agent(&self.identity.agent_id)
            .unwrap()
            .unwrap();
        let before_roots = db.execution_root_entries().latest_all().unwrap();
        let before_occ = db.workspace_occupancies().latest_all().unwrap();
        let before_audits = db.audit_events().recent(None, 50).unwrap();

        let err = self
            .host
            .resolve_agent_deletion(&self.identity.agent_id, decision, "fixture-operator")
            .await
            .unwrap_err();
        assert!(
            matches!(err, PublicAgentError::DeleteForbidden { .. }),
            "expected DeleteForbidden (409), got {err:?}"
        );
        assert!(
            format!("{err:?}")
                .to_lowercase()
                .contains(&expected_substr.to_lowercase()),
            "expected error containing {expected_substr:?}, got {err:?}"
        );
        assert_eq!(
            db.agent_deletions()
                .latest_for_agent(&self.identity.agent_id)
                .unwrap()
                .unwrap(),
            before_job
        );
        assert_eq!(
            db.execution_root_entries().latest_all().unwrap(),
            before_roots
        );
        assert_eq!(db.workspace_occupancies().latest_all().unwrap(), before_occ);
        assert_eq!(
            serde_json::to_value(db.audit_events().recent(None, 50).unwrap()).unwrap(),
            serde_json::to_value(before_audits).unwrap()
        );
    }
}

#[tokio::test]
async fn unversioned_workspace_order_reconcile_then_reverify_completes_original_job_with_diagnostics_and_no_start_hint(
) {
    let mut fx = UnversionedMissingFixture::new("unver-order1", true).await;
    let db = fx.host.runtime_db();
    let agent = fx.identity.agent_id.clone();
    let ws_id = fx.root.workspace_id.clone();
    let root_id = fx.root.execution_root_id.clone();

    // 1. Freshly parked job includes structured diagnostic with exact root and workspace.
    let conflict = fx
        .job
        .workspace_conflict
        .as_ref()
        .expect("fresh stop must carry workspace_conflict diagnostic");
    assert_eq!(conflict.conflict_type, "unversioned_missing_worktree");
    assert_eq!(
        conflict.execution_root_id.as_deref(),
        Some(root_id.as_str())
    );
    assert!(conflict.next_step.contains(&ws_id));
    assert!(conflict.next_step.contains(&root_id));
    assert!(conflict.next_step.contains("reverify-workspace"));

    // 2. Deleting agent list / roster entries MUST NOT emit a `start` lifecycle hint.
    fx.host.refresh_agent_list().unwrap();
    let snapshot = fx.host.agent_roster_snapshot().unwrap();
    let snap_entry = snapshot
        .agents
        .iter()
        .find(|e| e.agent.identity.agent_id == agent)
        .expect("parked Deleting agent must appear in roster snapshot");
    assert_eq!(
        snap_entry.agent.identity.status,
        AgentRegistryStatus::Deleting
    );
    assert!(!snap_entry.agent.lifecycle.accepts_external_messages);
    assert_eq!(
        snap_entry.agent.lifecycle.operator_hint.as_deref(),
        Some(AgentLifecycleHint::DELETING_OPERATOR_HINT)
    );
    assert!(
        !snap_entry
            .agent
            .lifecycle
            .operator_hint
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .contains("start"),
        "Deleting roster entry must not hint start: {:?}",
        snap_entry.agent.lifecycle
    );

    let list = fx.host.list_agent_entries().await.unwrap();
    let list_entry = list
        .iter()
        .find(|e| e.identity.agent_id == agent)
        .expect("parked Deleting agent must appear in agent list");
    assert!(!list_entry.lifecycle.accepts_external_messages);
    assert_eq!(
        list_entry.lifecycle.operator_hint.as_deref(),
        Some(AgentLifecycleHint::DELETING_OPERATOR_HINT)
    );
    assert!(!list_entry
        .lifecycle
        .operator_hint
        .as_deref()
        .unwrap_or_default()
        .to_lowercase()
        .contains("start"));

    // 3. Migrate-handoff-policy stays ineligible (`unversioned_policy`); quarantine-worktree
    //    and #5450 resume-workspace stay strictly rejected (never relaxed).
    let migrate_pf = fx
        .host
        .preflight_deletion_policy_migration(
            &agent,
            fx.identity.incarnation,
            &fx.job.deletion_id,
            None,
        )
        .await
        .unwrap();
    assert!(!migrate_pf.eligible);
    assert_eq!(migrate_pf.reason_code, "unversioned_policy");

    fx.assert_reverify_rejected(
        AgentDeletionResolution::QuarantineWorktree {
            execution_root_id: root_id.clone(),
        },
        "reverify-workspace",
    )
    .await;
    fx.assert_reverify_rejected(
        AgentDeletionResolution::ResumeWorkspace {
            incarnation: fx.identity.incarnation,
            deletion_id: fx.job.deletion_id.clone(),
            execution_root_id: root_id.clone(),
        },
        "owner or authorization",
    )
    .await;

    // 4. Historical job without `workspace_conflict` or root ID in `last_error`:
    //    read-only status endpoints reconstruct exact workspace/root without writes or wakes.
    let mut legacy_job = fx.job.clone();
    legacy_job.workspace_conflict = None;
    legacy_job.last_error = Some(
        "missing worktree without a verified removal intent; review its registration by ID".into(),
    );
    db.agent_deletions().update(&legacy_job).unwrap();
    fx.job = legacy_job;

    let audit_seq_before = db.audit_events().latest_event_seq(None).unwrap();
    let (_, status_job) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let status_conflict = status_job
        .as_ref()
        .and_then(|j| j.workspace_conflict.as_ref())
        .expect("read-only delete-status must reconstruct candidate root");
    assert_eq!(
        status_conflict.conflict_type,
        "unversioned_missing_worktree"
    );
    assert_eq!(
        status_conflict.execution_root_id.as_deref(),
        Some(root_id.as_str())
    );
    assert!(status_conflict.next_step.contains(&ws_id));
    assert!(status_conflict.next_step.contains("reverify-workspace"));

    let listed = fx
        .host
        .operator_agent_deletions_needing_attention()
        .unwrap();
    let listed_job = listed
        .iter()
        .find(|j| j.deletion_id == fx.job.deletion_id)
        .expect("parked job must appear in needs_attention list");
    assert_eq!(
        listed_job
            .workspace_conflict
            .as_ref()
            .and_then(|c| c.execution_root_id.as_deref()),
        Some(root_id.as_str())
    );

    let record_view = db
        .agent_deletions()
        .record_by_deletion_id(&fx.job.deletion_id)
        .unwrap()
        .expect("record view");
    assert_eq!(
        record_view
            .job
            .as_ref()
            .and_then(|j| j.workspace_conflict.as_ref())
            .and_then(|c| c.execution_root_id.as_deref()),
        Some(root_id.as_str())
    );
    // Confirm read-only: zero DB writes, zero audit events, zero runtime loads!
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent(&agent)
            .unwrap()
            .unwrap(),
        fx.job
    );
    assert_eq!(
        db.audit_events().latest_event_seq(None).unwrap(),
        audit_seq_before
    );
    assert!(fx.host.deletion_runtime_absent(&agent).await);

    // 5. Order 1: Explicit workspace reconcile preview (read-only) -> Eligible,
    //    then apply -> detaches passive projection + archives root without reopening job.
    let git_refs_before = git(&fx.repo, &["show-ref"]);
    let preview = fx
        .host
        .reconcile_workspace_roots(ws_id.clone(), false, "fixture-operator".into())
        .await
        .unwrap();
    assert_eq!(preview.summary.eligible, 1);
    assert_eq!(
        preview.roots[0].outcome,
        WorkspaceReconcileOutcome::Eligible
    );
    assert!(preview.roots[0].evidence.contains(&agent));
    assert_eq!(
        db.audit_events().latest_event_seq(None).unwrap(),
        audit_seq_before
    );
    assert!(db
        .execution_root_entries()
        .get(&root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());

    let applied = fx
        .host
        .reconcile_workspace_roots(ws_id.clone(), true, "fixture-operator".into())
        .await
        .unwrap();
    assert_eq!(applied.summary.archived, 1);
    assert_eq!(
        applied.roots[0].outcome,
        WorkspaceReconcileOutcome::Archived
    );
    assert!(applied.roots[0].next_step.contains("reverify-workspace"));
    assert!(db
        .execution_root_entries()
        .get(&root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_some());
    // Reconcile must NOT auto-reopen the stopped deletion job!
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent(&agent)
            .unwrap()
            .unwrap(),
        fx.job
    );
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

    // Read-only status still identifies the archived root and exact recovery command.
    let (_, post_reconcile_job) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let post_conflict = post_reconcile_job
        .unwrap()
        .workspace_conflict
        .expect("reconstructed diagnostic after reconcile");
    assert_eq!(
        post_conflict.execution_root_id.as_deref(),
        Some(root_id.as_str())
    );
    assert!(post_conflict.next_step.contains("already archived"));
    assert!(post_conflict.next_step.contains("reverify-workspace"));

    // 6. Concurrent explicit `reverify_workspace` -> idempotent, Pending at Workspace,
    //    attempts preserved (not reset!), no deletion_handoffs row guessed, no removal_intent fabricated.
    let decision = fx.reverify_decision();
    let (res_a, res_b) = tokio::join!(
        fx.host
            .resolve_agent_deletion(&agent, decision.clone(), "fixture-operator"),
        fx.host
            .resolve_agent_deletion(&agent, decision.clone(), "fixture-operator")
    );
    let (_, pending_a, _) = res_a.unwrap();
    let (_, pending_b, _) = res_b.unwrap();
    assert_eq!(pending_a, pending_b);
    assert_eq!(pending_a.deletion_id, fx.job.deletion_id);
    assert_eq!(pending_a.status, AgentDeletionStatus::Pending);
    assert_eq!(pending_a.phase, AgentDeletionPhase::Workspace);
    assert_eq!(pending_a.attempts, 1, "must not reset retry budget");
    assert!(pending_a.workspace_reverify.is_some());
    let has_handoff: bool = db
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM deletion_handoffs WHERE deletion_id = ?1)",
                [&fx.job.deletion_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(
        !has_handoff,
        "must never guess or synthesize deletion_handoffs policy"
    );
    let archived_root = db.execution_root_entries().get(&root_id).unwrap().unwrap();
    assert!(
        archived_root
            .worktree
            .as_ref()
            .unwrap()
            .removal_intent
            .is_none(),
        "must never fabricate removal_intent"
    );

    // 7. Simulate daemon restart before worker execution: receipt survives and replay is idempotent.
    let config = (*fx.host.config()).clone();
    fx.host.shutdown().await.unwrap();
    drop(fx.host);
    fx.host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let (_, replay_after_restart, _) = fx
        .host
        .resolve_agent_deletion(&agent, decision.clone(), "fixture-operator")
        .await
        .unwrap();
    assert_eq!(replay_after_restart, pending_a);

    // 8. Worker executes original job -> re-verifies evidence, completes all phases -> Deleted/Completed!
    fx.host.execute_deletion_job(pending_a).await.unwrap();
    let (done_id, done_job) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let done_job = done_job.unwrap();
    assert_eq!(done_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job.deletion_id, fx.job.deletion_id);
    assert_eq!(done_job.status, AgentDeletionStatus::Completed);
    assert_eq!(done_job.phase, AgentDeletionPhase::Finalize);
    assert_eq!(done_job.attempts, 2);
    assert!(done_job.workspace_reverify.unwrap().consumed_at.is_some());

    // Post-completion replay is idempotent; exactly 1 reverified audit event.
    let (_, post_replay, _) = fx
        .host
        .resolve_agent_deletion(&agent, decision, "fixture-operator")
        .await
        .unwrap();
    assert_eq!(post_replay.status, AgentDeletionStatus::Completed);
    let audits = serde_json::to_string(
        &fx.host
            .runtime_db()
            .audit_events()
            .recent(None, 200)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        audits
            .matches("agent_deletion_workspace_reverified")
            .count(),
        1
    );
    assert!(audits.contains("workspace_reconciliation_deleting_projection_detached"));
    assert!(audits.contains("agent_deletion_unversioned_worktree_verified"));
    assert_eq!(git(&fx.repo, &["show-ref"]), git_refs_before);

    fx.host.shutdown().await.unwrap();
}
#[tokio::test]
async fn unversioned_workspace_order_reverify_with_registration_present_archives_and_completes_or_surfaces_other_blockers(
) {
    // Part A: Clean sample — registration still active (`removed_at = None`), recover directly.
    let fx = UnversionedMissingFixture::new("unver-order2", true).await;
    let db = fx.host.runtime_db();
    let agent = fx.identity.agent_id.clone();
    let root_id = fx.root.execution_root_id.clone();

    // Bump persisted attempts to 3 to verify budget preservation explicitly.
    let mut bumped = fx.job.clone();
    bumped.attempts = 3;
    db.agent_deletions().update(&bumped).unwrap();
    let git_refs_before = git(&fx.repo, &["show-ref"]);

    assert!(db
        .execution_root_entries()
        .get(&root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());

    let (_, pending, _) = fx
        .host
        .resolve_agent_deletion(&agent, fx.reverify_decision(), "fixture-operator")
        .await
        .unwrap();
    assert_eq!(pending.deletion_id, fx.job.deletion_id);
    assert_eq!(pending.status, AgentDeletionStatus::Pending);
    assert_eq!(pending.phase, AgentDeletionPhase::Workspace);
    assert_eq!(pending.attempts, 3, "must preserve existing attempt count");
    // Registration is not archived yet at decision time; worker re-verifies before archiving.
    assert!(db
        .execution_root_entries()
        .get(&root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());

    fx.host.execute_deletion_job(pending).await.unwrap();
    let (done_id, done_job) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let done_job = done_job.unwrap();
    assert_eq!(done_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job.deletion_id, fx.job.deletion_id);
    assert_eq!(done_job.status, AgentDeletionStatus::Completed);
    assert_eq!(done_job.attempts, 4);
    assert!(done_job.workspace_reverify.unwrap().consumed_at.is_some());

    let archived_root = db.execution_root_entries().get(&root_id).unwrap().unwrap();
    assert!(archived_root.removed_at.is_some());
    assert!(archived_root
        .worktree
        .as_ref()
        .unwrap()
        .removal_intent
        .is_none());
    let audits = serde_json::to_string(&db.audit_events().recent(None, 200).unwrap()).unwrap();
    assert!(audits.contains("agent_deletion_unversioned_worktree_archived"));
    assert_eq!(git(&fx.repo, &["show-ref"]), git_refs_before);
    fx.host.shutdown().await.unwrap();

    // Part B: Sample with a second dirty worktree — recovery archives the verified
    // missing root and MUST still surface the dirty worktree blocker (never skip Workspace).
    let fx2 = UnversionedMissingFixture::new("unver-order2-dirty", false).await;
    let db2 = fx2.host.runtime_db();
    let agent2 = fx2.identity.agent_id.clone();
    let root1_id = fx2.root.execution_root_id.clone();

    let dirty_checkout = fx2.git_dir.path().join("dirty-checkout");
    git(
        &fx2.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature-dirty",
            dirty_checkout.to_str().unwrap(),
        ],
    );
    std::fs::write(dirty_checkout.join("uncommitted.txt"), "keep-me").unwrap();
    let mut dirty_root =
        register_deletion_worktree_fixture(&fx2.host, &fx2.identity, &fx2.repo, &dirty_checkout);
    dirty_root.execution_root_id = format!("root-dirty-{agent2}");
    dirty_root.workspace_id = fx2.root.workspace_id.clone();
    dirty_root.created_at = fx2.root.created_at;
    db2.execution_root_entries().upsert(&dirty_root).unwrap();

    let (_, pending2, _) = fx2
        .host
        .resolve_agent_deletion(&agent2, fx2.reverify_decision(), "fixture-operator")
        .await
        .unwrap();
    assert_eq!(pending2.status, AgentDeletionStatus::Pending);
    let err = fx2.host.execute_deletion_job(pending2).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("dirty_or_unknown_worktree"),
        "expected dirty worktree blocker to surface, got: {err:#}"
    );
    let (still_deleting, reparked) = fx2.host.operator_agent_deletion_status(&agent2).unwrap();
    let reparked = reparked.unwrap();
    assert_eq!(still_deleting.status, AgentRegistryStatus::Deleting);
    assert_eq!(reparked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(reparked.phase, AgentDeletionPhase::Workspace);
    assert!(reparked
        .last_error
        .as_deref()
        .unwrap_or_default()
        .contains("dirty_or_unknown_worktree"));
    // Verified missing root R1 was safely archived and its receipt marked consumed;
    // dirty worktree R2 stays registered and untouched on disk!
    assert!(db2
        .execution_root_entries()
        .get(&root1_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_some());
    assert!(reparked.workspace_reverify.unwrap().consumed_at.is_some());
    assert!(db2
        .execution_root_entries()
        .get(&dirty_root.execution_root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());
    assert_eq!(
        std::fs::read_to_string(dirty_checkout.join("uncommitted.txt")).unwrap(),
        "keep-me"
    );
    fx2.host.shutdown().await.unwrap();
}

#[tokio::test]
async fn unversioned_workspace_rejects_unsafe_conditions_ambiguity_wrong_scope_drift_and_preserves_other_flows(
) {
    let fx = UnversionedMissingFixture::new("unver-rejects", true).await;
    let db = fx.host.runtime_db();
    let agent = fx.identity.agent_id.clone();
    let ws_id = fx.root.workspace_id.clone();
    let root_id = fx.root.execution_root_id.clone();

    // 1. Wrong incarnation and wrong deletion_id -> rejected with zero mutations.
    fx.assert_reverify_rejected(
        AgentDeletionResolution::ReverifyWorkspace {
            incarnation: fx.identity.incarnation + 99,
            deletion_id: fx.job.deletion_id.clone(),
        },
        "scope",
    )
    .await;
    fx.assert_reverify_rejected(
        AgentDeletionResolution::ReverifyWorkspace {
            incarnation: fx.identity.incarnation,
            deletion_id: "wrong-deletion-id".into(),
        },
        "unknown deletion",
    )
    .await;

    // 2. Wrong job mode (`CleanupRepair` and `ParentCleanup`) -> rejected.
    for mode in [
        AgentDeletionMode::CleanupRepair,
        AgentDeletionMode::ParentCleanup,
    ] {
        let mut altered = fx.job.clone();
        altered.mode = mode;
        db.agent_deletions().update(&altered).unwrap();
        fx.assert_reverify_rejected(fx.reverify_decision(), "not an eligible unversioned")
            .await;
    }
    db.agent_deletions().update(&fx.job).unwrap();

    // 3. Ambiguity on old record (no `workspace_conflict`) with 2 missing managed worktrees ->
    //    read-only status does NOT guess root ID, and reverify rejects!
    let mut legacy_job = fx.job.clone();
    legacy_job.workspace_conflict = None;
    legacy_job.last_error = Some(
        "missing worktree without a verified removal intent; review its registration by ID".into(),
    );
    db.agent_deletions().update(&legacy_job).unwrap();
    let mut second_missing = fx.root.clone();
    second_missing.execution_root_id = format!("root-second-missing-{agent}");
    second_missing.filesystem_path = fx.git_dir.path().join("second-missing-checkout");
    db.execution_root_entries().upsert(&second_missing).unwrap();

    let (_, ambig_job) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let ambig_conflict = ambig_job
        .unwrap()
        .workspace_conflict
        .expect("ambiguous diagnostic");
    assert_eq!(
        ambig_conflict.conflict_type,
        "unversioned_missing_worktree_ambiguous"
    );
    assert!(
        ambig_conflict.execution_root_id.is_none(),
        "must never guess an execution_root_id when ambiguous"
    );
    fx.assert_reverify_rejected(fx.reverify_decision(), "ambiguous")
        .await;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM execution_root_entries WHERE execution_root_id = ?1",
            [&second_missing.execution_root_id],
        )?;
        Ok(())
    })
    .unwrap();
    db.agent_deletions().update(&fx.job).unwrap();

    // 4. Path reappeared on disk -> rejected; reconcile reports Present/Uncertain, never archives.
    std::fs::create_dir(&fx.checkout).unwrap();
    std::fs::write(fx.checkout.join("reappeared.txt"), "keep").unwrap();
    fx.assert_reverify_rejected(fx.reverify_decision(), "absence")
        .await;
    let rec_present = fx
        .host
        .reconcile_workspace_roots(ws_id.clone(), true, "fixture-operator".into())
        .await
        .unwrap();
    assert_eq!(rec_present.summary.archived, 0);
    assert_eq!(
        std::fs::read_to_string(fx.checkout.join("reappeared.txt")).unwrap(),
        "keep"
    );
    std::fs::remove_dir_all(&fx.checkout).unwrap();

    // 5. Git inventory still lists worktree (directory deleted without git worktree remove) -> rejected.
    let checkout_str = fx.checkout.to_str().unwrap();
    git(
        &fx.repo,
        &["worktree", "add", "-q", checkout_str, "feature-unversioned"],
    );
    std::fs::remove_dir_all(&fx.checkout).unwrap();
    assert!(!fx.checkout.exists());
    fx.assert_reverify_rejected(fx.reverify_decision(), "absence")
        .await;
    git(&fx.repo, &["worktree", "prune"]);

    // 6. Unproven repository identity (generation missing) -> rejected.
    let mut no_gen = fx.root.clone();
    no_gen.worktree.as_mut().unwrap().generation = None;
    db.execution_root_entries().upsert(&no_gen).unwrap();
    fx.assert_reverify_rejected(fx.reverify_decision(), "not an eligible")
        .await;
    db.execution_root_entries().upsert(&fx.root).unwrap();

    // 7. Wrong registration incarnation -> rejected.
    let mut wrong_inc = fx.root.clone();
    wrong_inc
        .worktree
        .as_mut()
        .unwrap()
        .registered_by_incarnation = Some(fx.identity.incarnation + 1);
    db.execution_root_entries().upsert(&wrong_inc).unwrap();
    fx.assert_reverify_rejected(fx.reverify_decision(), "not an eligible")
        .await;
    db.execution_root_entries().upsert(&fx.root).unwrap();

    // 8. Active nonterminal task referencing root -> both reconcile and reverify reject!
    let task = TaskRecord {
        id: crate::ids::task_id(),
        agent_id: "other-task-owner".into(),
        kind: TaskKind::WorktreeSubagentTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({
            "worktree": {
                "worktree_path": fx.root.filesystem_path,
                "registration": {
                    "execution_root_id": root_id,
                    "generation_token": fx.root.worktree.as_ref().unwrap().generation.as_ref().unwrap().token,
                }
            }
        })),
        recovery: None,
    };
    db.tasks().upsert(&task).unwrap();
    let rec_task = fx
        .host
        .reconcile_workspace_roots(ws_id.clone(), true, "fixture-operator".into())
        .await
        .unwrap();
    assert_eq!(
        rec_task.roots[0].outcome,
        WorkspaceReconcileOutcome::Referenced
    );
    fx.assert_reverify_rejected(fx.reverify_decision(), "nonterminal task")
        .await;
    let mut done_task = task.clone();
    done_task.status = TaskStatus::Completed;
    done_task.updated_at = Utc::now();
    db.tasks().upsert(&done_task).unwrap();

    // 9. Another holder's projection and occupancy -> both reconcile and reverify reject!
    let mut other_state = AgentState::new("other-holder");
    other_state.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: ws_id.clone(),
        workspace_anchor: fx.repo.clone(),
        execution_root_id: root_id.clone(),
        execution_root: fx.root.filesystem_path.clone(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: fx.root.filesystem_path.clone(),
        occupancy_id: None,
        projection_metadata: None,
    });
    db.agent_states().upsert_for_fixture(&other_state).unwrap();
    let rec_other = fx
        .host
        .reconcile_workspace_roots(ws_id.clone(), true, "fixture-operator".into())
        .await
        .unwrap();
    assert_eq!(
        rec_other.roots[0].outcome,
        WorkspaceReconcileOutcome::Referenced
    );
    fx.assert_reverify_rejected(fx.reverify_decision(), "another agent")
        .await;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_states WHERE agent_id = 'other-holder'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    let other_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-foreign-holder".into(),
        execution_root_id: root_id.clone(),
        workspace_id: ws_id.clone(),
        holder_agent_id: "other-holder".into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    db.workspace_occupancies().upsert(&other_occ).unwrap();
    fx.assert_reverify_rejected(fx.reverify_decision(), "occupancy held by another agent")
        .await;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM workspace_occupancies WHERE occupancy_id = 'occ-foreign-holder'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    // Unreleased active occupancy on the root even by the same agent -> rejected!
    let self_active_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-self-still-active".into(),
        execution_root_id: root_id.clone(),
        workspace_id: ws_id.clone(),
        holder_agent_id: agent.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    db.workspace_occupancies().upsert(&self_active_occ).unwrap();
    fx.assert_reverify_rejected(fx.reverify_decision(), "active occupancy")
        .await;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM workspace_occupancies WHERE occupancy_id = 'occ-self-still-active'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    // Shared authorization with another agent -> rejected!
    let mut shared_root = fx.root.clone();
    shared_root
        .worktree
        .as_mut()
        .unwrap()
        .authorized_agent_ids
        .push("co-holder".into());
    db.execution_root_entries().upsert(&shared_root).unwrap();
    fx.assert_reverify_rejected(fx.reverify_decision(), "not an eligible")
        .await;
    db.execution_root_entries().upsert(&fx.root).unwrap();

    // 10. Residual unsettled queue entry -> repair preview still reports blockers,
    //     reconcile refuses to detach, and reverify rejects without deleting queue rows!
    let queued_entry = QueueEntryRecord {
        message_id: crate::ids::message_id(),
        agent_id: agent.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    db.queue_entries().upsert(&queued_entry).unwrap();
    let repair_preview = fx.host.inspect_deletion_repair(&agent).await.unwrap();
    assert!(repair_preview
        .diagnostic
        .blockers
        .iter()
        .any(|b| b == "workspace_handoff_unsettled"));
    assert!(repair_preview
        .diagnostic
        .blockers
        .iter()
        .any(|b| b.starts_with("residual_queue_entries:")));
    let rec_unsettled = fx
        .host
        .reconcile_workspace_roots(ws_id.clone(), true, "fixture-operator".into())
        .await
        .unwrap();
    assert_eq!(
        rec_unsettled.roots[0].outcome,
        WorkspaceReconcileOutcome::Referenced
    );
    fx.assert_reverify_rejected(fx.reverify_decision(), "queue_entries")
        .await;
    // Queue row must remain completely untouched (never force-deleted).
    let remaining_queue: i64 = db
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM queue_entries WHERE agent_id = ?1",
                [&agent],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(remaining_queue, 1);
    db.transaction(|tx| {
        tx.execute("DELETE FROM queue_entries WHERE agent_id = ?1", [&agent])?;
        Ok(())
    })
    .unwrap();

    // 11. Concurrent drift between decision and worker execution -> worker detects drift,
    //     invalidates receipt, re-parks cleanly without archiving or touching recreated path;
    //     after clearing drift, re-submitting reverify preserves attempts and completes!
    let (_, pending, _) = fx
        .host
        .resolve_agent_deletion(&agent, fx.reverify_decision(), "fixture-operator")
        .await
        .unwrap();
    assert_eq!(pending.status, AgentDeletionStatus::Pending);
    assert_eq!(pending.attempts, 1);

    // Path reappears after approval, before worker executes!
    std::fs::create_dir(&fx.checkout).unwrap();
    std::fs::write(fx.checkout.join("drift.txt"), "untouched").unwrap();
    assert!(fx.host.execute_deletion_job(pending).await.is_err());

    let (still_deleting, reparked) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let reparked = reparked.unwrap();
    assert_eq!(still_deleting.status, AgentRegistryStatus::Deleting);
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
    assert_eq!(
        reparked
            .workspace_conflict
            .as_ref()
            .map(|c| c.conflict_type.as_str()),
        Some("workspace_reverify_evidence_changed")
    );
    let invalidated = reparked.workspace_reverify.as_ref().unwrap();
    assert!(invalidated.consumed_at.is_none());
    assert!(invalidated.invalidated_at.is_some());
    assert_eq!(
        std::fs::read_to_string(fx.checkout.join("drift.txt")).unwrap(),
        "untouched"
    );
    assert!(db
        .execution_root_entries()
        .get(&root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());

    // Remove drifted directory, re-submit reverify_workspace -> preserves attempts & completes!
    std::fs::remove_dir_all(&fx.checkout).unwrap();
    let (_, re_pending, _) = fx
        .host
        .resolve_agent_deletion(&agent, fx.reverify_decision(), "fixture-operator")
        .await
        .unwrap();
    assert_eq!(re_pending.status, AgentDeletionStatus::Pending);
    assert_eq!(
        re_pending.attempts, reparked.attempts,
        "re-submission after drift must not reset attempts"
    );
    fx.host.execute_deletion_job(re_pending).await.unwrap();
    let (done_id, done_job) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let done_job = done_job.unwrap();
    assert_eq!(done_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job.deletion_id, fx.job.deletion_id);
    assert_eq!(done_job.status, AgentDeletionStatus::Completed);
    assert!(done_job.workspace_reverify.unwrap().consumed_at.is_some());

    fx.host.shutdown().await.unwrap();
}

#[tokio::test]
async fn unversioned_workspace_two_roots_b_drift_restart_and_retry_stays_pinned_to_b_and_leaves_a_untouched(
) {
    let mut fx = UnversionedMissingFixture::new("unver-two-roots", true).await;
    let agent = fx.identity.agent_id.clone();
    let root_b = fx.root.clone();
    let root_b_id = root_b.execution_root_id.clone();

    // Register an earlier root A (created_at < B.created_at) that is still in use on disk.
    let checkout_a = fx.git_dir.path().join("checkout-a");
    git(
        &fx.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature-a-present",
            checkout_a.to_str().unwrap(),
        ],
    );
    std::fs::write(checkout_a.join("in-use.txt"), "keep-root-a").unwrap();
    let mut root_a =
        register_deletion_worktree_fixture(&fx.host, &fx.identity, &fx.repo, &checkout_a);
    root_a.execution_root_id = format!("root-a-earlier-{agent}");
    root_a.workspace_id = root_b.workspace_id.clone();
    root_a.created_at = root_b.created_at - chrono::Duration::milliseconds(10);
    assert!(
        root_a.created_at >= fx.identity.created_at && root_a.created_at < root_b.created_at,
        "A must sort strictly before B by created_at"
    );
    fx.host
        .runtime_db()
        .execution_root_entries()
        .upsert(&root_a)
        .unwrap();

    // Issue reverify_workspace for B (the missing worktree).
    let decision = fx.reverify_decision();
    let (_, pending, _) = fx
        .host
        .resolve_agent_deletion(&agent, decision.clone(), "fixture-operator")
        .await
        .unwrap();
    assert_eq!(pending.status, AgentDeletionStatus::Pending);
    assert_eq!(pending.attempts, 1);

    // Drift B's passive projection in `agent_states` before worker execution!
    let original_state = fx
        .host
        .runtime_db()
        .agent_states()
        .latest(&agent)
        .unwrap()
        .unwrap();
    let mut drifted_state = original_state.clone();
    drifted_state.active_workspace_entry = None;
    fx.host
        .runtime_db()
        .agent_states()
        .upsert_for_fixture(&drifted_state)
        .unwrap();

    // Simulate restart before worker consumes the receipt.
    let config = (*fx.host.config()).clone();
    fx.host.shutdown().await.unwrap();
    drop(fx.host);
    fx.host = RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("done")))
        .unwrap();

    // Worker detects digest mismatch on B -> must stay pinned to B, NEVER pick earlier root A!
    assert!(fx.host.execute_deletion_job(pending).await.is_err());
    let (_, reparked) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let reparked = reparked.unwrap();
    assert_eq!(reparked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(reparked.phase, AgentDeletionPhase::Workspace);
    let drift_conflict = reparked
        .workspace_conflict
        .as_ref()
        .expect("drift diagnostic");
    assert_eq!(
        drift_conflict.conflict_type,
        "workspace_reverify_evidence_changed"
    );
    assert_eq!(
        drift_conflict.execution_root_id.as_deref(),
        Some(root_b_id.as_str()),
        "drift re-park must remain pinned to original target B, never earlier root A"
    );
    assert!(reparked
        .workspace_reverify
        .as_ref()
        .unwrap()
        .invalidated_at
        .is_some());
    // Neither A nor B was archived during drift.
    assert!(fx
        .host
        .runtime_db()
        .execution_root_entries()
        .get(&root_a.execution_root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());
    assert!(fx
        .host
        .runtime_db()
        .execution_root_entries()
        .get(&root_b_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());

    // Simulate another restart while parked on drift.
    fx.host.shutdown().await.unwrap();
    drop(fx.host);
    fx.host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();

    // Restore B's projection and retry reverify_workspace -> MUST re-verify B (not A)!
    fx.host
        .runtime_db()
        .agent_states()
        .upsert_for_fixture(&original_state)
        .unwrap();
    let (_, retried, _) = fx
        .host
        .resolve_agent_deletion(&agent, decision.clone(), "fixture-operator")
        .await
        .unwrap();
    assert_eq!(retried.status, AgentDeletionStatus::Pending);
    assert_eq!(retried.attempts, reparked.attempts);

    // Worker consumes B's receipt (archiving ONLY B), then surfaces A's dirty worktree blocker!
    let err = fx.host.execute_deletion_job(retried).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("dirty_or_unknown_worktree"),
        "expected dirty worktree blocker for A after B is archived, got: {err:#}"
    );
    let (_, after_b) = fx.host.operator_agent_deletion_status(&agent).unwrap();
    let after_b = after_b.unwrap();
    assert!(after_b.workspace_reverify.unwrap().consumed_at.is_some());
    assert!(
        fx.host
            .runtime_db()
            .execution_root_entries()
            .get(&root_b_id)
            .unwrap()
            .unwrap()
            .removed_at
            .is_some(),
        "B must be archived"
    );
    let root_a_after = fx
        .host
        .runtime_db()
        .execution_root_entries()
        .get(&root_a.execution_root_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        root_a_after, root_a,
        "A registration must remain completely unchanged"
    );
    assert_eq!(
        std::fs::read_to_string(checkout_a.join("in-use.txt")).unwrap(),
        "keep-root-a"
    );

    fx.host.shutdown().await.unwrap();

    // Legacy/missing target receipt test: if a receipt has no persisted execution_root_id target
    // in `runtime_metadata`, both worker consumption and drift retry MUST refuse to guess!
    let fx_legacy = UnversionedMissingFixture::new("unver-legacy-receipt", false).await;
    let legacy_agent = fx_legacy.identity.agent_id.clone();
    let legacy_root_id = fx_legacy.root.execution_root_id.clone();
    let (_, pending_legacy, _) = fx_legacy
        .host
        .resolve_agent_deletion(
            &legacy_agent,
            fx_legacy.reverify_decision(),
            "fixture-operator",
        )
        .await
        .unwrap();
    let target_key = format!(
        "agent_deletion_unversioned_reverify_target:{}",
        fx_legacy.job.deletion_id
    );
    fx_legacy
        .host
        .runtime_db()
        .transaction(|tx| {
            tx.execute("DELETE FROM runtime_metadata WHERE key = ?1", [&target_key])?;
            Ok(())
        })
        .unwrap();

    assert!(fx_legacy
        .host
        .execute_deletion_job(pending_legacy)
        .await
        .is_err());
    let (_, parked_legacy) = fx_legacy
        .host
        .operator_agent_deletion_status(&legacy_agent)
        .unwrap();
    let parked_legacy = parked_legacy.unwrap();
    assert_eq!(parked_legacy.status, AgentDeletionStatus::NeedsAttention);
    let conflict = parked_legacy
        .workspace_conflict
        .as_ref()
        .expect("legacy drift conflict");
    assert_eq!(
        conflict.conflict_type,
        "workspace_reverify_evidence_changed"
    );
    assert!(
        conflict.execution_root_id.is_none(),
        "legacy receipt without persisted target must not guess execution_root_id"
    );
    assert!(fx_legacy
        .host
        .runtime_db()
        .execution_root_entries()
        .get(&legacy_root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());

    // Subsequent drift retry must also refuse to guess!
    fx_legacy
        .assert_reverify_rejected(fx_legacy.reverify_decision(), "refusing to guess")
        .await;
    fx_legacy.host.shutdown().await.unwrap();
}
