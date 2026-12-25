use super::*;
use anyhow::bail;
use chrono::Utc;
use holon_domain::execution_types::WorkspaceAccessMode;
use holon_domain::{
    AgentDeletionPhase, AgentDeletionStatus, AgentIdentityRecord, AgentKind, AgentOwnership,
    AgentProfilePreset, AgentRegistryStatus, AgentVisibility, ExecutionRootEntry,
    WorkspaceOccupancyRecord, WorktreeArtifactMetadata, WorktreeProvenance,
};
use std::{path::Path, process::Command};

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git").current_dir(path).args(args).output()?;
    if !output.status.success() {
        bail!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(output.stdout)
}

#[tokio::test]
async fn legacy_absence_requires_all_inventories_and_a_quiet_root() -> Result<()> {
    let (_home, host) = crate::runtime::http_test_support::test_host();
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    git(&base, &["init", "-q"])?;
    let workspace = host.ensure_workspace_entry(base.clone())?;
    let root = ExecutionRootEntry {
        execution_root_id: "legacy-missing".into(),
        workspace_id: workspace.workspace_id.clone(),
        filesystem_path: base.join("missing"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: Utc::now(),
        removed_at: None,
    };
    host.runtime_db().execution_root_entries().upsert(&root)?;
    let run = |apply| {
        host.reconcile_workspace_roots(workspace.workspace_id.clone(), apply, "operator".into())
    };
    std::fs::create_dir(&root.filesystem_path)?;
    assert_eq!(run(true).await?.summary.repository_identity_unproven, 1);
    std::fs::remove_dir(&root.filesystem_path)?;
    assert_eq!(run(false).await?.summary.eligible, 1);
    assert_eq!(run(true).await?.summary.archived, 1);
    assert_eq!(run(true).await?.summary.already_removed, 1);
    Ok(())
}

#[tokio::test]
async fn preview_is_read_only_and_apply_rechecks_occupancy_then_resumes() -> Result<()> {
    use crate::runtime::{http_test_support::test_host, worktree_evidence::capture_generation};
    let (_home, host) = test_host();
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let repo = base.join("repo");
    let checkout = base.join("checkout");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    )?;
    let checkout_path = checkout.to_str().context("test path")?;
    git(
        &repo,
        &["worktree", "add", "-q", "-b", "feature", checkout_path],
    )?;
    let common = repo.join(".git");
    let admin = common.join("worktrees/checkout");
    let workspace = host.ensure_workspace_entry(repo.clone())?;
    let make_root = |id: &str, workspace_id: &str| ExecutionRootEntry {
        execution_root_id: id.to_string(),
        workspace_id: workspace_id.to_string(),
        filesystem_path: checkout.clone(),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: Utc::now(),
        removed_at: None,
    };
    let mut root = make_root("root-reconcile", &workspace.workspace_id);
    root.worktree = Some(WorktreeArtifactMetadata {
        provenance: WorktreeProvenance::RuntimeCreated,
        registered_by_agent_id: None,
        registered_by_incarnation: None,
        authorized_agent_ids: Vec::new(),
        branch: Some("feature".to_string()),
        branch_ref: Some("refs/heads/feature".to_string()),
        head_commit: None,
        detached: false,
        requested_base_ref: None,
        resolved_base_commit: None,
        generation: Some(capture_generation(&checkout, &common, &admin)?),
        git_common_dir: Some(common),
        git_dir: Some(admin),
        removal_intent: None,
        last_cleanup: None,
        availability: None,
    });
    let db = host.runtime_db();
    db.execution_root_entries().upsert(&root)?;
    let unrelated_path = base.join("unrelated");
    std::fs::create_dir(&unrelated_path)?;
    let unrelated = host.ensure_workspace_entry(unrelated_path)?;
    let mut unrelated_root = make_root("root-unrelated", &unrelated.workspace_id);
    unrelated_root.filesystem_path = base.join("other-checkout");
    db.execution_root_entries().upsert(&unrelated_root)?;

    git(&repo, &["worktree", "remove", checkout_path])?;
    let inventory = git(&repo, &["worktree", "list", "--porcelain"])?;
    let branches = git(&repo, &["show-ref", "--heads"])?;

    let holder = AgentIdentityRecord::new(
        "reconcile-deleted-holder",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&holder)?;
    db.agent_identities().upsert(&holder)?;
    let legacy = WorkspaceOccupancyRecord {
        occupancy_id: "occ-legacy".into(),
        execution_root_id: root.execution_root_id.clone(),
        workspace_id: root.workspace_id.clone(),
        holder_agent_id: holder.agent_id.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    let (_, deletion, created) = host
        .begin_public_agent_deletion(&holder.agent_id, false, "test-operator")
        .await
        .expect("admit fixture deletion");
    assert!(created);
    host.execute_deletion_job(deletion).await?;
    let tombstone = host
        .agent_identity_record(&holder.agent_id)?
        .context("fixture deletion did not persist a tombstone")?;
    let completed = db
        .agent_deletions()
        .latest_for_agent(&holder.agent_id)?
        .context("fixture deletion did not persist its job")?;
    assert_eq!(tombstone.status, AgentRegistryStatus::Deleted);
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(completed.phase, AgentDeletionPhase::Finalize);
    assert!(completed.completed_at.is_some());
    // Current deletion/admission would not leave this row active. Seed only
    // the historical residue, not the terminal identity or deletion proof.
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO workspace_occupancies
                 (occupancy_id, execution_root_id, workspace_id, holder_agent_id,
                  access_mode, acquired_at, payload_json)
                 VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, ?6)",
            rusqlite::params![
                legacy.occupancy_id,
                legacy.execution_root_id,
                legacy.workspace_id,
                legacy.holder_agent_id,
                holon_storage::codec::timestamp(legacy.acquired_at),
                serde_json::to_string(&legacy)?,
            ],
        )?;
        Ok(())
    })?;

    let run = |apply| {
        host.reconcile_workspace_roots(
            workspace.workspace_id.clone(),
            apply,
            "test-operator".to_string(),
        )
    };
    let preview_occupancies = db.workspace_occupancies().latest_all()?;
    let preview_audit_seq = db.audit_events().latest_event_seq(None)?;
    let preview = run(false).await?;
    assert_eq!(preview.roots.len(), 1);
    assert_eq!(preview.roots[0].outcome, Outcome::Eligible);
    assert!(preview.roots[0]
        .evidence
        .contains(legacy.occupancy_id.as_str()));
    assert!(preview.roots[0].released_occupancy_ids.is_empty());
    assert!(!db.audit_events().has_event_by_id(&preview.batch_id)?);
    assert_eq!(db.audit_events().latest_event_seq(None)?, preview_audit_seq);
    assert_eq!(
        db.workspace_occupancies().latest_all()?,
        preview_occupancies
    );
    assert_eq!(
        db.execution_root_entries().get(&root.execution_root_id)?,
        Some(root.clone())
    );

    // A task can reference the root only through its task-owned registration.
    // Neither the preview nor the write path may release a proven stale
    // occupancy while that nonterminal reference survives.
    let mut task = crate::types::TaskRecord {
        id: crate::ids::task_id(),
        agent_id: "reconcile-task-owner".into(),
        kind: crate::types::TaskKind::ChildAgentTask,
        status: crate::types::TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({
            "worktree": {"registration": {
                "execution_root_id": root.execution_root_id,
                "generation_token": root.worktree.as_ref().unwrap().generation.as_ref().unwrap().token,
            }},
        })),
        recovery: None,
    };
    db.tasks().upsert(&task)?;
    for apply in [false, true] {
        let blocked = run(apply).await?;
        assert_eq!(blocked.roots[0].outcome, Outcome::Referenced);
        assert!(blocked.roots[0].released_occupancy_ids.is_empty());
    }
    assert_eq!(
        db.workspace_occupancies().latest_all()?,
        preview_occupancies
    );
    assert_eq!(
        db.execution_root_entries().get(&root.execution_root_id)?,
        Some(root.clone())
    );
    task.status = crate::types::TaskStatus::Completed;
    task.updated_at = Utc::now();
    db.tasks().upsert(&task)?;

    let mut occupancy = WorkspaceOccupancyRecord {
        occupancy_id: "occ-after-preview".to_string(),
        execution_root_id: root.execution_root_id.clone(),
        workspace_id: root.workspace_id.clone(),
        holder_agent_id: "unproven-holder".to_string(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    db.workspace_occupancies().upsert(&occupancy)?;
    let blocked_occupancies = db.workspace_occupancies().latest_all()?;
    let blocked = run(true).await?;
    assert_eq!(blocked.roots[0].outcome, Outcome::Referenced);
    assert!(blocked.roots[0].released_occupancy_ids.is_empty());
    assert_eq!(
        db.workspace_occupancies().latest_all()?,
        blocked_occupancies
    );
    assert_eq!(
        db.execution_root_entries().get(&root.execution_root_id)?,
        Some(root.clone())
    );

    occupancy.released_at = Some(Utc::now());
    db.workspace_occupancies().upsert(&occupancy)?;

    // The checkout alone is not enough: apply must not trust a previous
    // preview if the canonical repository is no longer available.
    let displaced_repo = base.join("displaced-repo");
    std::fs::rename(&repo, &displaced_repo)?;
    let uncertain = run(true).await?;
    assert_eq!(uncertain.roots[0].outcome, Outcome::Uncertain);
    assert!(uncertain.roots[0].released_occupancy_ids.is_empty());
    assert_eq!(
        db.execution_root_entries().get(&root.execution_root_id)?,
        Some(root.clone())
    );
    std::fs::rename(&displaced_repo, &repo)?;

    let applied = run(true).await?;
    assert_eq!(applied.summary.archived, 1);
    assert_eq!(
        applied.roots[0].released_occupancy_ids,
        [legacy.occupancy_id.clone()]
    );
    assert!(db.audit_events().has_event_by_id(&applied.batch_id)?);
    let applied_occupancies = db.workspace_occupancies().latest_all()?;
    let released = applied_occupancies
        .iter()
        .find(|row| row.occupancy_id == legacy.occupancy_id)
        .context("legacy occupancy row was lost instead of released")?;
    assert!(released.released_at.is_some());
    assert_eq!(
        *released,
        WorkspaceOccupancyRecord {
            released_at: released.released_at,
            ..legacy.clone()
        }
    );
    assert!(applied_occupancies.contains(&occupancy));
    let audits: Vec<_> = db
        .audit_events()
        .recent(None, 32)?
        .into_iter()
        .filter(|event| event.kind == "workspace_reconciliation_occupancies_released")
        .collect();
    assert_eq!(audits.len(), 1);
    assert_eq!(
        audits[0].data,
        json!({
            "batch_id": applied.batch_id,
            "workspace_id": workspace.workspace_id,
            "execution_root_id": root.execution_root_id,
            "released": [{
                "occupancy_id": legacy.occupancy_id,
                "holder_agent_id": legacy.holder_agent_id,
                "identity_revision": tombstone.revision,
                "incarnation": tombstone.incarnation,
                "deletion_id": completed.deletion_id,
                "deletion_completed_at": completed.completed_at,
            }],
        })
    );
    let archived = db
        .execution_root_entries()
        .get(&root.execution_root_id)?
        .unwrap();
    assert!(archived.removed_at.is_some());
    assert_eq!(run(true).await?.roots[0].outcome, Outcome::AlreadyRemoved);
    assert_eq!(
        db.execution_root_entries().get(&root.execution_root_id)?,
        Some(archived)
    );
    assert_eq!(
        db.execution_root_entries()
            .get(&unrelated_root.execution_root_id)?,
        Some(unrelated_root)
    );
    assert_eq!(git(&repo, &["worktree", "list", "--porcelain"])?, inventory);
    assert_eq!(git(&repo, &["show-ref", "--heads"])?, branches);
    assert!(!checkout.exists());

    let mut historical = root.clone();
    historical.execution_root_id = "root-before-repository-proof".into();
    historical.worktree.as_mut().unwrap().generation = None;
    db.execution_root_entries().upsert(&historical)?;
    for replace_repository in [false, true] {
        if replace_repository {
            std::fs::rename(&repo, &displaced_repo)?;
            git(
                &base,
                &["clone", "-q", "--no-local", "displaced-repo", "repo"],
            )?;
        }
        assert!(!checkout.exists());
        assert_eq!(git(&repo, &["worktree", "list", "--porcelain"])?, inventory);
        for apply in [false, true] {
            let report = run(apply).await?;
            // An unrelated workspace cannot supply a complete Git inventory.
            assert_eq!(report.summary.uncertain, 1);
            let item = report
                .roots
                .iter()
                .find(|item| item.execution_root_id == historical.execution_root_id)
                .context("historical root is missing from reconciliation")?;
            assert_eq!(item.outcome, Outcome::Uncertain);
            assert!(item.released_occupancy_ids.is_empty());
            assert_eq!(
                db.execution_root_entries()
                    .get(&historical.execution_root_id)?,
                Some(historical.clone())
            );
        }
    }
    Ok(())
}

fn init_git_repo(repo: &Path) -> Result<()> {
    std::fs::create_dir_all(repo)?;
    git(repo, &["init", "-q", "-b", "main"])?;
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    )?;
    Ok(())
}

fn make_normal_root(
    id: &str,
    workspace_id: &str,
    filesystem_path: std::path::PathBuf,
    common: &Path,
    admin: std::path::PathBuf,
    branch: &str,
    generation: holon_domain::WorktreeGeneration,
    created_at: chrono::DateTime<Utc>,
) -> ExecutionRootEntry {
    ExecutionRootEntry {
        execution_root_id: id.to_string(),
        workspace_id: workspace_id.to_string(),
        filesystem_path,
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: None,
            registered_by_incarnation: None,
            authorized_agent_ids: Vec::new(),
            branch: Some(branch.to_string()),
            branch_ref: Some(format!("refs/heads/{branch}")),
            head_commit: None,
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            generation: Some(generation),
            git_common_dir: Some(common.to_path_buf()),
            git_dir: Some(admin),
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
        created_at,
        removed_at: None,
    }
}

#[cfg(unix)]
struct ChmodGuard {
    path: std::path::PathBuf,
    original_mode: u32,
}

#[cfg(unix)]
impl ChmodGuard {
    fn set(path: &Path, mode: u32) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let original_mode = std::fs::metadata(path)?.permissions().mode();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        Ok(Self {
            path: path.to_path_buf(),
            original_mode,
        })
    }
}

#[cfg(unix)]
impl Drop for ChmodGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            &self.path,
            std::fs::Permissions::from_mode(self.original_mode),
        );
    }
}

#[tokio::test]
async fn preview_reuses_inventory_across_large_mixed_batch_without_per_root_scans() -> Result<()> {
    use crate::runtime::{
        http_test_support::test_host,
        worktree_evidence::{capture_generation, test_hooks::GitCallRecorder},
    };
    use chrono::Duration as ChronoDuration;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;

    // Four registered project Git repositories plus one agent_home workspace.
    let mut repos = Vec::new();
    for index in 0..4 {
        let repo = base.join(format!("repo-{index}"));
        init_git_repo(&repo)?;
        host.ensure_workspace_entry(repo.clone())?;
        repos.push(repo);
    }
    let agent_home_dir = base.join("agent-home");
    std::fs::create_dir_all(&agent_home_dir)?;
    let mut agent_home_ws = WorkspaceEntry::new("ws-agent-home", agent_home_dir, None);
    agent_home_ws.workspace_kind = Some("agent_home".to_string());
    db.workspace_entries().upsert(&agent_home_ws)?;

    let target_repo = repos[0].clone();
    let target_ws = host.ensure_workspace_entry(target_repo.clone())?;
    let common = target_repo.join(".git");

    // Capture a real repository birth timestamp from a temporary linked checkout.
    let seed_checkout = base.join("seed-checkout");
    git(
        &target_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "seed",
            seed_checkout.to_str().context("seed path")?,
        ],
    )?;
    let seed_admin = common.join("worktrees/seed-checkout");
    let seed_gen = capture_generation(&seed_checkout, &common, &seed_admin)?;
    git(
        &target_repo,
        &[
            "worktree",
            "remove",
            seed_checkout.to_str().context("seed path")?,
        ],
    )?;

    let worktrees_dir = base.join("worktrees");
    std::fs::create_dir_all(&worktrees_dir)?;
    let t0 = Utc::now();
    let mut seq = 0i64;
    let mut next_ts = || {
        seq += 1;
        t0 + ChronoDuration::milliseconds(seq)
    };

    // Seed an initial small batch (10 missing: 5 normal + 5 legacy) to establish
    // the exact constant Git call count for missing roots across 4 repositories.
    let mut expected_order = Vec::new();
    let add_missing_batch = |db: &crate::runtime_db::RuntimeDb,
                             expected_order: &mut Vec<(String, Outcome)>,
                             next_ts: &mut dyn FnMut() -> chrono::DateTime<Utc>,
                             normal_range: std::ops::Range<usize>,
                             legacy_range: std::ops::Range<usize>|
     -> Result<()> {
        for i in normal_range {
            let id = format!("normal-missing-{i:03}");
            let mut gen = seed_gen.clone();
            gen.token = format!("{i:032x}");
            let root = make_normal_root(
                &id,
                &target_ws.workspace_id,
                worktrees_dir.join(&id),
                &common,
                common.join("worktrees").join(&id),
                &format!("branch-{id}"),
                gen,
                next_ts(),
            );
            db.execution_root_entries().upsert(&root)?;
            expected_order.push((id, Outcome::Eligible));
        }
        for i in legacy_range {
            let id = format!("legacy-missing-{i:03}");
            let root = ExecutionRootEntry {
                execution_root_id: id.clone(),
                workspace_id: target_ws.workspace_id.clone(),
                filesystem_path: worktrees_dir.join(&id),
                root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                worktree: None,
                created_at: next_ts(),
                removed_at: None,
            };
            db.execution_root_entries().upsert(&root)?;
            expected_order.push((id, Outcome::Eligible));
        }
        Ok(())
    };

    add_missing_batch(db, &mut expected_order, &mut next_ts, 0..5, 0..5)?;

    let recorder = GitCallRecorder::under(&base);
    let small_preview = host
        .reconcile_workspace_roots(target_ws.workspace_id.clone(), false, "operator".into())
        .await?;
    let small_calls = recorder.snapshot();
    assert_eq!(small_preview.summary.eligible, 10);

    // Expand to 74 eligible missing roots (38 normal + 36 legacy), plus 2 referenced
    // missing roots (76 total missing >= 69), 4 surviving live checkouts, 1 mismatched
    // surviving checkout, 1 legacy existing checkout, and 2 already-removed tombstones.
    add_missing_batch(db, &mut expected_order, &mut next_ts, 5..38, 5..36)?;

    // Measure again with 74 missing roots (still zero present roots): Git calls must be
    // identical to the 10-missing-root preview because repository count is fixed.
    recorder.clear();
    let large_missing_preview = host
        .reconcile_workspace_roots(target_ws.workspace_id.clone(), false, "operator".into())
        .await?;
    let large_missing_calls = recorder.snapshot();
    assert_eq!(large_missing_preview.summary.eligible, 74);
    assert_eq!(
        large_missing_calls.len(),
        small_calls.len(),
        "adding 64 more missing roots across the same 4 repos must not add Git calls: small={} large={}",
        small_calls.len(),
        large_missing_calls.len()
    );

    // Add 2 referenced missing roots (1 normal + 1 legacy).
    for (id, is_normal) in [("referenced-normal", true), ("referenced-legacy", false)] {
        let root = if is_normal {
            let mut gen = seed_gen.clone();
            gen.token = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
            make_normal_root(
                id,
                &target_ws.workspace_id,
                worktrees_dir.join(id),
                &common,
                common.join("worktrees").join(id),
                "branch-ref",
                gen,
                next_ts(),
            )
        } else {
            ExecutionRootEntry {
                execution_root_id: id.into(),
                workspace_id: target_ws.workspace_id.clone(),
                filesystem_path: worktrees_dir.join(id),
                root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                worktree: None,
                created_at: next_ts(),
                removed_at: None,
            }
        };
        db.execution_root_entries().upsert(&root)?;
        db.workspace_occupancies()
            .upsert(&WorkspaceOccupancyRecord {
                occupancy_id: format!("occ-{id}"),
                execution_root_id: id.into(),
                workspace_id: target_ws.workspace_id.clone(),
                holder_agent_id: "active-holder".into(),
                access_mode: WorkspaceAccessMode::ExclusiveWrite,
                acquired_at: Utc::now(),
                released_at: None,
            })?;
        expected_order.push((id.into(), Outcome::Referenced));
    }

    // Add 4 surviving live worktrees + 1 mismatched live worktree.
    for i in 0..5 {
        let id = format!("present-live-{i:02}");
        let checkout = worktrees_dir.join(&id);
        let branch = format!("live-{i:02}");
        git(
            &target_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                checkout.to_str().context("live path")?,
            ],
        )?;
        let admin = common.join("worktrees").join(&id);
        let generation = capture_generation(&checkout, &common, &admin)?;
        let mut root = make_normal_root(
            &id,
            &target_ws.workspace_id,
            checkout,
            &common,
            admin,
            &branch,
            generation,
            next_ts(),
        );
        if i == 4 {
            // Simulate branch drift on the 5th live checkout -> checkout_identity_mismatch.
            root.worktree.as_mut().unwrap().branch_ref = Some("refs/heads/other-branch".into());
            expected_order.push((id, Outcome::Uncertain));
        } else {
            expected_order.push((id, Outcome::Present));
        }
        db.execution_root_entries().upsert(&root)?;
    }

    // Add 1 legacy root whose path exists on disk -> RepositoryIdentityUnproven.
    let legacy_existing_path = worktrees_dir.join("legacy-existing");
    std::fs::create_dir(&legacy_existing_path)?;
    db.execution_root_entries().upsert(&ExecutionRootEntry {
        execution_root_id: "legacy-existing".into(),
        workspace_id: target_ws.workspace_id.clone(),
        filesystem_path: legacy_existing_path,
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: next_ts(),
        removed_at: None,
    })?;
    expected_order.push((
        "legacy-existing".into(),
        Outcome::RepositoryIdentityUnproven,
    ));

    // Add 2 already-removed tombstones -> AlreadyRemoved.
    for i in 0..2 {
        let id = format!("already-removed-{i:02}");
        db.execution_root_entries().upsert(&ExecutionRootEntry {
            execution_root_id: id.clone(),
            workspace_id: target_ws.workspace_id.clone(),
            filesystem_path: worktrees_dir.join(&id),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            worktree: None,
            created_at: next_ts(),
            removed_at: Some(Utc::now()),
        })?;
        expected_order.push((id, Outcome::AlreadyRemoved));
    }

    let audit_seq_before = db.audit_events().latest_event_seq(None)?;
    let occupancies_before = db.workspace_occupancies().latest_all()?;

    recorder.clear();
    let preview = host
        .reconcile_workspace_roots(target_ws.workspace_id.clone(), false, "operator".into())
        .await?;
    let mixed_calls = recorder.snapshot();

    // Verify complete summary, exact ordering, per-root reasons, and read-only guarantees.
    assert!(!preview.applied);
    assert_eq!(preview.roots.len(), expected_order.len());
    assert_eq!(preview.summary.eligible, 74);
    assert_eq!(preview.summary.referenced, 2);
    assert_eq!(preview.summary.present, 4);
    assert_eq!(preview.summary.uncertain, 1);
    assert_eq!(preview.summary.repository_identity_unproven, 1);
    assert_eq!(preview.summary.already_removed, 2);
    assert_eq!(preview.summary.archived, 0);
    assert_eq!(preview.summary.failed, 0);
    for (actual, (expected_id, expected_outcome)) in preview.roots.iter().zip(expected_order.iter())
    {
        assert_eq!(actual.execution_root_id, *expected_id);
        assert_eq!(
            actual.outcome, *expected_outcome,
            "unexpected outcome for {}: evidence={}",
            actual.execution_root_id, actual.evidence
        );
        assert!(!actual.evidence.is_empty());
        assert!(!actual.next_step.is_empty());
        assert!(actual.released_occupancy_ids.is_empty());
    }
    let mismatch_item = preview
        .roots
        .iter()
        .find(|r| r.execution_root_id == "present-live-04")
        .context("missing mismatched root")?;
    assert!(mismatch_item
        .evidence
        .contains("checkout_identity_mismatch"));

    // Preview must make zero durable changes.
    assert!(!db.audit_events().has_event_by_id(&preview.batch_id)?);
    assert_eq!(db.audit_events().latest_event_seq(None)?, audit_seq_before);
    assert_eq!(db.workspace_occupancies().latest_all()?, occupancies_before);

    // Deterministic Git call count assertions:
    // - Anchor identity (`--show-toplevel`): 1 for the target workspace.
    // - `--git-common-dir`: at most 1 per registered project repo (4 total, not per-root).
    // - Inventory (`worktree list`): at most 1 per repo (plus 1 `-z` fallback probe on old Git
    //   and 1 `--porcelain` call for `checkout_mismatch` on present roots).
    // - Per-live-checkout `--resolve-git-dir`: 4 (for the 4 matching present roots).
    let count_matching = |needle: &str| {
        mixed_calls
            .iter()
            .filter(|call| call.args.iter().any(|arg| arg == needle))
            .count()
    };
    assert_eq!(count_matching("--show-toplevel"), 1);
    assert_eq!(count_matching("--git-common-dir"), 4);
    assert_eq!(count_matching("--resolve-git-dir"), 4);
    let worktree_list_calls = mixed_calls
        .iter()
        .filter(|call| call.args.first().map(String::as_str) == Some("worktree"))
        .count();
    assert!(
        worktree_list_calls <= 6,
        "expected O(repos) worktree list calls for 4 repos + present checkout_mismatch, got {worktree_list_calls}: {mixed_calls:?}"
    );
    Ok(())
}

#[tokio::test]
async fn preview_is_conservative_on_errors_and_apply_rejects_drift_with_fresh_evidence(
) -> Result<()> {
    use crate::runtime::{
        http_test_support::test_host,
        worktree_evidence::{capture_generation, test_hooks::GitCallRecorder, with_git_budget},
    };
    use chrono::Duration as ChronoDuration;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;

    let repo_a = base.join("repo-a");
    let repo_b = base.join("repo-b");
    init_git_repo(&repo_a)?;
    init_git_repo(&repo_b)?;
    let ws_a = host.ensure_workspace_entry(repo_a.clone())?;
    let _ws_b = host.ensure_workspace_entry(repo_b.clone())?;
    let common_a = repo_a.join(".git");

    // Capture a valid generation for repo_a.
    let checkout_a = base.join("checkout-a");
    git(
        &repo_a,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat-a",
            checkout_a.to_str().context("path")?,
        ],
    )?;
    let admin_a = common_a.join("worktrees/checkout-a");
    let gen_a = capture_generation(&checkout_a, &common_a, &admin_a)?;
    git(
        &repo_a,
        &["worktree", "remove", checkout_a.to_str().context("path")?],
    )?;

    let t0 = Utc::now();
    let normal_root = make_normal_root(
        "normal-1",
        &ws_a.workspace_id,
        checkout_a.clone(),
        &common_a,
        admin_a.clone(),
        "feat-a",
        gen_a.clone(),
        t0,
    );
    let normal_root_2 = make_normal_root(
        "normal-2",
        &ws_a.workspace_id,
        base.join("checkout-a2"),
        &common_a,
        common_a.join("worktrees/checkout-a2"),
        "feat-a2",
        {
            let mut g = gen_a.clone();
            g.token = "22222222222222222222222222222222".into();
            g
        },
        t0 + ChronoDuration::milliseconds(1),
    );
    let legacy_root = ExecutionRootEntry {
        execution_root_id: "legacy-1".into(),
        workspace_id: ws_a.workspace_id.clone(),
        filesystem_path: base.join("legacy-missing-1"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: t0 + ChronoDuration::milliseconds(2),
        removed_at: None,
    };
    let legacy_root_2 = ExecutionRootEntry {
        execution_root_id: "legacy-2".into(),
        workspace_id: ws_a.workspace_id.clone(),
        filesystem_path: base.join("legacy-missing-2"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: t0 + ChronoDuration::milliseconds(3),
        removed_at: None,
    };
    for root in [&normal_root, &normal_root_2, &legacy_root, &legacy_root_2] {
        db.execution_root_entries().upsert(root)?;
    }

    let run =
        |apply| host.reconcile_workspace_roots(ws_a.workspace_id.clone(), apply, "operator".into());
    let outcome_of = |report: &WorkspaceReconcileReport, id: &str| {
        report
            .roots
            .iter()
            .find(|r| r.execution_root_id == id)
            .map(|r| r.outcome)
    };

    // Baseline healthy preview: all 4 are Eligible.
    let healthy = run(false).await?;
    assert_eq!(healthy.summary.eligible, 4);

    // 1. Git timeout: zero Git budget must fail closed for both normal and legacy roots.
    let timed_out = with_git_budget(std::time::Duration::ZERO, || {
        host.reconcile_workspace_roots_blocking(&ws_a.workspace_id, false, "operator")
    })?;
    assert_eq!(timed_out.summary.eligible, 0);
    assert_eq!(timed_out.summary.uncertain, 4);

    // 2. Permission failure on sibling repo_b (Unix, non-root): legacy roots must fail
    // closed (Uncertain), while normal roots belonging solely to healthy repo_a remain Eligible.
    #[cfg(unix)]
    {
        let _chmod = ChmodGuard::set(&repo_b, 0o000)?;
        if std::fs::read_dir(&repo_b).is_err() {
            let recorder = GitCallRecorder::under(&base);
            let perm_report = run(false).await?;
            assert_eq!(
                outcome_of(&perm_report, "normal-1"),
                Some(Outcome::Eligible)
            );
            assert_eq!(
                outcome_of(&perm_report, "normal-2"),
                Some(Outcome::Eligible)
            );
            assert_eq!(
                outcome_of(&perm_report, "legacy-1"),
                Some(Outcome::Uncertain)
            );
            assert_eq!(
                outcome_of(&perm_report, "legacy-2"),
                Some(Outcome::Uncertain)
            );
            // repo_b failure is cached within the preview batch so legacy-2 does not re-probe it.
            let repo_b_calls = recorder
                .snapshot()
                .into_iter()
                .filter(|call| call.path == repo_b)
                .count();
            assert!(
                repo_b_calls <= 1,
                "failing sibling repo should be probed at most once per preview, got {repo_b_calls}"
            );
        }
    }

    // 3. Repository replacement at repo_a: normal roots must be Uncertain (never Eligible).
    let displaced = base.join("repo-a-displaced");
    std::fs::rename(&repo_a, &displaced)?;
    git(
        &base,
        &["clone", "-q", "--no-local", "repo-a-displaced", "repo-a"],
    )?;
    let replaced_preview = run(false).await?;
    assert_eq!(
        outcome_of(&replaced_preview, "normal-1"),
        Some(Outcome::Uncertain)
    );
    assert_eq!(
        outcome_of(&replaced_preview, "normal-2"),
        Some(Outcome::Uncertain)
    );
    std::fs::remove_dir_all(&repo_a)?;
    std::fs::rename(&displaced, &repo_a)?;

    // 4. Cross-request freshness & preview -> apply drift rejection:
    // Preview reports all 4 Eligible, then drift happens before the next preview and before apply.
    let pre_drift = run(false).await?;
    assert_eq!(pre_drift.summary.eligible, 4);

    // Drift A: checkout_a reappears in Git inventory (and directory removed without git worktree remove).
    git(
        &repo_a,
        &[
            "worktree",
            "add",
            "-q",
            checkout_a.to_str().context("path")?,
            "feat-a",
        ],
    )?;
    std::fs::remove_dir_all(&checkout_a)?;
    // Drift B: legacy_root path reappears on disk.
    std::fs::create_dir(&legacy_root.filesystem_path)?;
    // Drift C: live occupancy appears on legacy_root_2.
    let mut occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ-drift".into(),
        execution_root_id: legacy_root_2.execution_root_id.clone(),
        workspace_id: ws_a.workspace_id.clone(),
        holder_agent_id: "live-holder".into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    db.workspace_occupancies().upsert(&occ)?;

    // A fresh preview must NOT reuse the previous preview's cache.
    let post_drift_preview = run(false).await?;
    assert_eq!(
        outcome_of(&post_drift_preview, "normal-1"),
        Some(Outcome::Uncertain)
    );
    assert_eq!(
        outcome_of(&post_drift_preview, "normal-2"),
        Some(Outcome::Eligible)
    );
    assert_eq!(
        outcome_of(&post_drift_preview, "legacy-1"),
        Some(Outcome::RepositoryIdentityUnproven)
    );
    assert_eq!(
        outcome_of(&post_drift_preview, "legacy-2"),
        Some(Outcome::Referenced)
    );

    // Apply must reject all drifted roots while archiving only the still-clean normal-2.
    let drifted_apply = run(true).await?;
    assert_eq!(
        outcome_of(&drifted_apply, "normal-1"),
        Some(Outcome::Uncertain)
    );
    assert_eq!(
        outcome_of(&drifted_apply, "normal-2"),
        Some(Outcome::Archived)
    );
    assert_eq!(
        outcome_of(&drifted_apply, "legacy-1"),
        Some(Outcome::RepositoryIdentityUnproven)
    );
    assert_eq!(
        outcome_of(&drifted_apply, "legacy-2"),
        Some(Outcome::Referenced)
    );
    assert!(db
        .execution_root_entries()
        .get("normal-1")?
        .unwrap()
        .removed_at
        .is_none());
    assert!(db
        .execution_root_entries()
        .get("legacy-1")?
        .unwrap()
        .removed_at
        .is_none());
    assert!(db
        .execution_root_entries()
        .get("legacy-2")?
        .unwrap()
        .removed_at
        .is_none());

    // Clear all drifts, then verify apply re-collects fresh authoritative Git evidence per root
    // (does not share preview cache across roots) and archives cleanly.
    git(&repo_a, &["worktree", "prune"])?;
    std::fs::remove_dir(&legacy_root.filesystem_path)?;
    occ.released_at = Some(Utc::now());
    db.workspace_occupancies().upsert(&occ)?;

    let recorder = GitCallRecorder::under(&base);
    let final_apply = run(true).await?;
    let apply_calls = recorder.snapshot();
    assert_eq!(final_apply.summary.archived, 3);
    assert_eq!(final_apply.summary.already_removed, 1);
    assert!(db.audit_events().has_event_by_id(&final_apply.batch_id)?);

    // Apply archived 1 normal root (2 rev-parse + worktree list, done twice: before ref check +
    // archive_absent recheck) and 2 legacy roots (2 repos * 2 checks each = >= 8 worktree list calls).
    let show_toplevel_calls = apply_calls
        .iter()
        .filter(|call| call.args.iter().any(|arg| arg == "--show-toplevel"))
        .count();
    let worktree_list_calls = apply_calls
        .iter()
        .filter(|call| call.args.first().map(String::as_str) == Some("worktree"))
        .count();
    assert!(
        show_toplevel_calls >= 2,
        "apply must re-verify repository identity before and during archive, got {show_toplevel_calls}"
    );
    assert!(
        worktree_list_calls >= 10,
        "apply must run uncached per-root Git inventory checks (2 repos * 2 checks per legacy root + normal double check), got {worktree_list_calls}"
    );
    Ok(())
}

#[tokio::test]
async fn external_git_remove_and_rm_prune_archive_with_5841_protection_and_restart_tombstone(
) -> Result<()> {
    use crate::provider::StubProvider;
    use crate::runtime::{
        workspace::{WorkspaceExecutionObservation, WorkspaceExecutionState},
        worktree_evidence::{capture_generation, test_hooks::GitCallRecorder},
    };
    use crate::system::WorkspaceUsageIntent;
    use chrono::Duration as ChronoDuration;
    use std::sync::Arc;

    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let open_host = || -> Result<RuntimeHost> {
        let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.user_home_dir = None;
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))
    };
    let host = open_host()?;
    let db = host.runtime_db();
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let repo = base.join("repo");
    init_git_repo(&repo)?;
    let workspace = host.ensure_workspace_entry(repo.clone())?;
    let common = repo.join(".git");
    let t0 = Utc::now();

    // Create two worktrees: one removed via `git worktree remove`, one via `rm -rf` + `git worktree prune`.
    let wt_remove = base.join("wt-git-remove");
    let wt_rm_prune = base.join("wt-rm-prune");
    let wt_pending_intent = base.join("wt-pending-intent");
    let wt_ambiguous_a = base.join("wt-ambiguous");
    for (path, branch) in [
        (&wt_remove, "feat-git-remove"),
        (&wt_rm_prune, "feat-rm-prune"),
        (&wt_pending_intent, "feat-pending-intent"),
        (&wt_ambiguous_a, "feat-ambiguous"),
    ] {
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().context("wt path")?,
            ],
        )?;
    }

    let make = |id: &str, path: &Path, branch: &str, seq: i64| -> Result<ExecutionRootEntry> {
        let name = path.file_name().unwrap().to_str().unwrap();
        let admin = common.join("worktrees").join(name);
        let generation = capture_generation(path, &common, &admin)?;
        Ok(make_normal_root(
            id,
            &workspace.workspace_id,
            path.to_path_buf(),
            &common,
            admin,
            branch,
            generation,
            t0 + ChronoDuration::milliseconds(seq),
        ))
    };
    let root_remove = make("root-git-remove", &wt_remove, "feat-git-remove", 1)?;
    let root_rm_prune = make("root-rm-prune", &wt_rm_prune, "feat-rm-prune", 2)?;
    let mut root_pending_intent = make(
        "root-pending-intent",
        &wt_pending_intent,
        "feat-pending-intent",
        3,
    )?;
    root_pending_intent
        .worktree
        .as_mut()
        .unwrap()
        .removal_intent = Some("explicit:unsettled-op".into());
    let root_ambiguous_a = make("root-ambiguous-a", &wt_ambiguous_a, "feat-ambiguous", 4)?;
    let mut root_ambiguous_b = root_ambiguous_a.clone();
    root_ambiguous_b.execution_root_id = "root-ambiguous-b".into();
    root_ambiguous_b.created_at = t0 + ChronoDuration::milliseconds(5);

    for root in [
        &root_remove,
        &root_rm_prune,
        &root_pending_intent,
        &root_ambiguous_a,
        &root_ambiguous_b,
    ] {
        db.execution_root_entries().upsert(root)?;
    }
    // Guarantee occupancy table is completely empty (no occupancy or prior Holon removal intent required).
    assert!(db.workspace_occupancies().latest_all()?.is_empty());

    // External removals:
    // 1) `git worktree remove`
    git(
        &repo,
        &["worktree", "remove", wt_remove.to_str().context("path")?],
    )?;
    // 2) manual `rm -rf` followed by `git worktree prune`
    std::fs::remove_dir_all(&wt_rm_prune)?;
    git(&repo, &["worktree", "prune"])?;
    // 3) remove pending-intent & ambiguous checkouts externally too
    git(
        &repo,
        &[
            "worktree",
            "remove",
            wt_pending_intent.to_str().context("path")?,
        ],
    )?;
    git(
        &repo,
        &[
            "worktree",
            "remove",
            wt_ambiguous_a.to_str().context("path")?,
        ],
    )?;

    let git_inventory_before = git(&repo, &["worktree", "list", "--porcelain"])?;
    let git_branches_before = git(&repo, &["show-ref", "--heads"])?;

    fn item_of<'a>(report: &'a WorkspaceReconcileReport, id: &str) -> &'a WorkspaceReconcileRoot {
        report
            .roots
            .iter()
            .find(|r| r.execution_root_id == id)
            .unwrap()
    }

    // #5841 protection: live executions (`Running` and `ExitUnknown`) protect both roots even
    // with zero active projections and zero occupancy rows.
    for (exec_id, root, state) in [
        (
            "exec-live-running",
            &root_remove,
            WorkspaceExecutionState::Running,
        ),
        (
            "exec-live-exit-unknown",
            &root_rm_prune,
            WorkspaceExecutionState::ExitUnknown,
        ),
    ] {
        let obs = WorkspaceExecutionObservation {
            execution_id: exec_id.into(),
            holder_agent_id: "exec-holder".into(),
            holder_incarnation: Some(1),
            workspace_id: Some(workspace.workspace_id.clone()),
            execution_root_id: Some(root.execution_root_id.clone()),
            root_generation: root
                .worktree
                .as_ref()
                .and_then(|w| w.generation.as_ref())
                .map(|g| g.token.clone()),
            execution_root_path: Some(root.filesystem_path.clone()),
            intent: Some(WorkspaceUsageIntent::Write),
            state,
        };
        host.registry_for_test()
            .register_live_execution_observation(obs);
    }
    for apply in [false, true] {
        let report = host
            .reconcile_workspace_roots(workspace.workspace_id.clone(), apply, "op".into())
            .await?;
        for id in ["root-git-remove", "root-rm-prune"] {
            assert_eq!(
                item_of(&report, id).outcome,
                Outcome::Referenced,
                "live execution must block archival for {id} on apply={apply}"
            );
            assert!(db
                .execution_root_entries()
                .get(id)?
                .unwrap()
                .removed_at
                .is_none());
        }
    }
    host.registry_for_test()
        .clear_live_execution_observation("exec-live-running");
    host.registry_for_test()
        .clear_live_execution_observation("exec-live-exit-unknown");

    // Preview (apply=false): strictly zero writes and reuses per-repo Git inventory.
    let audit_seq_before = db.audit_events().latest_event_seq(None)?;
    let recorder = GitCallRecorder::under(&base);
    let preview = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), false, "op".into())
        .await?;
    let preview_calls = recorder.snapshot();
    assert!(!preview.applied);
    assert_eq!(
        item_of(&preview, "root-git-remove").outcome,
        Outcome::Eligible
    );
    assert_eq!(
        item_of(&preview, "root-rm-prune").outcome,
        Outcome::Eligible
    );
    assert_eq!(
        item_of(&preview, "root-pending-intent").outcome,
        Outcome::Uncertain
    );
    assert!(item_of(&preview, "root-pending-intent")
        .evidence
        .starts_with("pending_operation:"));
    assert_eq!(
        item_of(&preview, "root-ambiguous-a").outcome,
        Outcome::Uncertain
    );
    assert!(item_of(&preview, "root-ambiguous-a")
        .evidence
        .contains("ambiguous_registration:"));
    assert_eq!(
        item_of(&preview, "root-ambiguous-b").outcome,
        Outcome::Uncertain
    );
    // Zero DB/audit writes on preview.
    assert!(!db.audit_events().has_event_by_id(&preview.batch_id)?);
    assert_eq!(db.audit_events().latest_event_seq(None)?, audit_seq_before);
    for id in ["root-git-remove", "root-rm-prune"] {
        assert!(db
            .execution_root_entries()
            .get(id)?
            .unwrap()
            .removed_at
            .is_none());
    }
    // Single-repo preview reuses inventory (at most 1 worktree list call across 5 roots).
    let preview_list_calls = preview_calls
        .iter()
        .filter(|c| c.args.first().map(String::as_str) == Some("worktree"))
        .count();
    assert!(
        preview_list_calls <= 2,
        "preview must reuse repo worktree list across roots, got {preview_list_calls}: {preview_calls:?}"
    );

    // Explicit apply: fresh recheck + archive ONLY the two eligible generations.
    recorder.clear();
    let applied = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), true, "op".into())
        .await?;
    let apply_calls = recorder.snapshot();
    assert!(applied.applied);
    assert_eq!(applied.summary.archived, 2);
    for id in ["root-git-remove", "root-rm-prune"] {
        let item = item_of(&applied, id);
        assert_eq!(item.outcome, Outcome::Archived);
        assert!(
            item.evidence.contains("does not attest physical removal"),
            "archived evidence must not claim physical removal: {}",
            item.evidence
        );
    }
    assert_eq!(
        item_of(&applied, "root-pending-intent").outcome,
        Outcome::Uncertain
    );
    assert_eq!(
        item_of(&applied, "root-ambiguous-a").outcome,
        Outcome::Uncertain
    );
    let apply_list_calls = apply_calls
        .iter()
        .filter(|c| c.args.first().map(String::as_str) == Some("worktree"))
        .count();
    assert!(
        apply_list_calls >= 4,
        "apply must freshly re-verify before and during archive for each root, got {apply_list_calls}"
    );

    let archived_remove = db.execution_root_entries().get("root-git-remove")?.unwrap();
    let archived_rm_prune = db.execution_root_entries().get("root-rm-prune")?.unwrap();
    assert!(archived_remove.removed_at.is_some());
    assert!(archived_rm_prune.removed_at.is_some());
    assert!(db
        .execution_root_entries()
        .get("root-pending-intent")?
        .unwrap()
        .removed_at
        .is_none());
    assert!(db
        .execution_root_entries()
        .get("root-ambiguous-a")?
        .unwrap()
        .removed_at
        .is_none());
    // Git inventory and branches are untouched.
    assert_eq!(
        git(&repo, &["worktree", "list", "--porcelain"])?,
        git_inventory_before
    );
    assert_eq!(git(&repo, &["show-ref", "--heads"])?, git_branches_before);

    // Repeat apply on same host -> same tombstone, AlreadyRemoved, never claims physical deletion.
    let repeated = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), true, "op".into())
        .await?;
    for (id, expected) in [
        ("root-git-remove", &archived_remove),
        ("root-rm-prune", &archived_rm_prune),
    ] {
        let item = item_of(&repeated, id);
        assert_eq!(item.outcome, Outcome::AlreadyRemoved);
        assert!(item.evidence.contains("does not attest physical removal"));
        assert_eq!(
            db.execution_root_entries().get(id)?.as_ref(),
            Some(expected)
        );
    }

    // Restart (reopen a fresh RuntimeHost on the same home_dir / SQLite DB) -> exact same tombstones.
    drop(host);
    let restarted = open_host()?;
    let after_restart = restarted
        .reconcile_workspace_roots(workspace.workspace_id.clone(), true, "op".into())
        .await?;
    for (id, expected) in [
        ("root-git-remove", &archived_remove),
        ("root-rm-prune", &archived_rm_prune),
    ] {
        let item = item_of(&after_restart, id);
        assert_eq!(item.outcome, Outcome::AlreadyRemoved);
        assert!(item.evidence.contains("does not attest physical removal"));
        assert_eq!(
            restarted
                .runtime_db()
                .execution_root_entries()
                .get(id)?
                .as_ref(),
            Some(expected)
        );
    }
    Ok(())
}

#[tokio::test]
async fn external_change_taxonomy_is_distinguishable_preserves_evidence_and_rejects_preview_to_apply_drift(
) -> Result<()> {
    use crate::runtime::{
        http_test_support::test_host,
        worktree_evidence::{capture_generation, test_hooks::GitCallRecorder, with_git_budget},
    };
    use chrono::Duration as ChronoDuration;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let repo = base.join("repo");
    init_git_repo(&repo)?;
    let workspace = host.ensure_workspace_entry(repo.clone())?;
    let common = repo.join(".git");
    let t0 = Utc::now();

    let wt_lingering = base.join("wt-lingering");
    let wt_moved_orig = base.join("wt-moved-orig");
    let wt_moved_dest = base.join("wt-moved-dest");
    let wt_recreated = base.join("wt-recreated");
    let wt_plain_replaced = base.join("wt-plain-replaced");
    let wt_drift = base.join("wt-drift");
    let perm_parent = base.join("perm-parent");
    std::fs::create_dir_all(&perm_parent)?;
    let wt_perm = perm_parent.join("wt-perm");

    for (path, branch) in [
        (&wt_lingering, "br-lingering"),
        (&wt_moved_orig, "br-moved"),
        (&wt_recreated, "br-recreated"),
        (&wt_plain_replaced, "br-plain"),
        (&wt_drift, "br-drift"),
        (&wt_perm, "br-perm"),
    ] {
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().context("wt path")?,
            ],
        )?;
    }

    let register = |id: &str, path: &Path, branch: &str, seq: i64| -> Result<ExecutionRootEntry> {
        let name = path.file_name().unwrap().to_str().unwrap();
        let admin = common.join("worktrees").join(name);
        let generation = capture_generation(path, &common, &admin)?;
        let root = make_normal_root(
            id,
            &workspace.workspace_id,
            path.to_path_buf(),
            &common,
            admin,
            branch,
            generation,
            t0 + ChronoDuration::milliseconds(seq),
        );
        db.execution_root_entries().upsert(&root)?;
        Ok(root)
    };
    let r_lingering = register("r-lingering", &wt_lingering, "br-lingering", 1)?;
    let r_moved = register("r-moved", &wt_moved_orig, "br-moved", 2)?;
    let r_recreated = register("r-recreated", &wt_recreated, "br-recreated", 3)?;
    let r_plain = register("r-plain", &wt_plain_replaced, "br-plain", 4)?;
    let r_drift = register("r-drift", &wt_drift, "br-drift", 5)?;
    let r_perm = register("r-perm", &wt_perm, "br-perm", 6)?;

    // 1. Path absent, Git still lists (rm -rf without prune).
    std::fs::remove_dir_all(&wt_lingering)?;

    // 2. Moved via `git worktree move` + file sentinel.
    std::fs::write(wt_moved_orig.join("sentinel-moved.txt"), "moved-sentinel")?;
    git(
        &repo,
        &[
            "worktree",
            "move",
            wt_moved_orig.to_str().context("orig")?,
            wt_moved_dest.to_str().context("dest")?,
        ],
    )?;

    // 3. Recreated worktree at same path with same branch + file sentinel.
    git(
        &repo,
        &[
            "worktree",
            "remove",
            wt_recreated.to_str().context("recreated")?,
        ],
    )?;
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            wt_recreated.to_str().context("recreated")?,
            "br-recreated",
        ],
    )?;
    std::fs::write(
        wt_recreated.join("sentinel-recreated.txt"),
        "recreated-sentinel",
    )?;

    // 4. Replaced with plain non-Git directory at same path + file sentinel.
    git(
        &repo,
        &[
            "worktree",
            "remove",
            wt_plain_replaced.to_str().context("plain")?,
        ],
    )?;
    std::fs::create_dir(&wt_plain_replaced)?;
    std::fs::write(
        wt_plain_replaced.join("sentinel-plain.txt"),
        "plain-sentinel",
    )?;

    // 5. Externally removed drift target (initially Eligible on preview).
    git(
        &repo,
        &["worktree", "remove", wt_drift.to_str().context("drift")?],
    )?;

    let git_inventory_snapshot = git(&repo, &["worktree", "list", "--porcelain"])?;
    let git_branches_snapshot = git(&repo, &["show-ref", "--heads"])?;

    fn item_of<'a>(report: &'a WorkspaceReconcileReport, id: &str) -> &'a WorkspaceReconcileRoot {
        report
            .roots
            .iter()
            .find(|r| r.execution_root_id == id)
            .unwrap()
    }

    // Preview distinguishes every external-change class and reuses Git inventory.
    let recorder = GitCallRecorder::under(&base);
    let preview = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), false, "op".into())
        .await?;
    let preview_calls = recorder.snapshot();
    assert_eq!(
        preview.summary.failed, 0,
        "taxonomy must not surface as Failed: {:?}",
        preview.roots
    );
    assert_eq!(item_of(&preview, "r-lingering").outcome, Outcome::Uncertain);
    assert!(
        item_of(&preview, "r-lingering")
            .evidence
            .starts_with("path_absent_git_listed:"),
        "lingering evidence: {}",
        item_of(&preview, "r-lingering").evidence
    );
    assert_eq!(item_of(&preview, "r-moved").outcome, Outcome::Uncertain);
    assert!(
        item_of(&preview, "r-moved")
            .evidence
            .starts_with("worktree_moved:")
            && item_of(&preview, "r-moved")
                .evidence
                .contains(&wt_moved_dest.display().to_string()),
        "moved evidence: {}",
        item_of(&preview, "r-moved").evidence
    );
    assert_eq!(item_of(&preview, "r-recreated").outcome, Outcome::Uncertain);
    assert!(
        item_of(&preview, "r-recreated")
            .evidence
            .starts_with("checkout_identity_mismatch"),
        "recreated evidence: {}",
        item_of(&preview, "r-recreated").evidence
    );
    assert_eq!(item_of(&preview, "r-plain").outcome, Outcome::Uncertain);
    assert!(
        item_of(&preview, "r-plain")
            .evidence
            .starts_with("checkout_identity_mismatch (path_replaced_unregistered):"),
        "plain replaced evidence: {}",
        item_of(&preview, "r-plain").evidence
    );
    assert_eq!(item_of(&preview, "r-drift").outcome, Outcome::Eligible);
    assert_eq!(item_of(&preview, "r-perm").outcome, Outcome::Present);
    let preview_worktree_lists = preview_calls
        .iter()
        .filter(|c| c.args.first().map(String::as_str) == Some("worktree"))
        .count();
    assert!(
        preview_worktree_lists <= 3,
        "preview must reuse inventory for same repo, got {preview_worktree_lists}"
    );

    // 6. Permission denied (Unix, non-root) is distinguishable from missing & Git failure.
    #[cfg(unix)]
    {
        let _chmod = ChmodGuard::set(&perm_parent, 0o000)?;
        if std::fs::read_dir(&perm_parent).is_err() {
            let perm_preview = host
                .reconcile_workspace_roots(workspace.workspace_id.clone(), false, "op".into())
                .await?;
            assert_eq!(item_of(&perm_preview, "r-perm").outcome, Outcome::Uncertain);
            assert!(
                item_of(&perm_preview, "r-perm")
                    .evidence
                    .starts_with("permission_denied:"),
                "permission denied evidence: {}",
                item_of(&perm_preview, "r-perm").evidence
            );
        }
    }

    // 7. Mount / repository uncertain (repo displaced) is distinguishable.
    let displaced = base.join("repo-displaced");
    std::fs::rename(&repo, &displaced)?;
    let mount_preview = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), false, "op".into())
        .await?;
    assert_eq!(mount_preview.summary.failed, 0);
    assert_eq!(
        item_of(&mount_preview, "r-drift").outcome,
        Outcome::Uncertain
    );
    assert!(
        item_of(&mount_preview, "r-drift")
            .evidence
            .starts_with("mount_or_repository_uncertain:"),
        "mount uncertain evidence: {}",
        item_of(&mount_preview, "r-drift").evidence
    );
    std::fs::rename(&displaced, &repo)?;

    // 8. Git probe failure (timeout) is distinguishable and never archives.
    let git_fail = with_git_budget(std::time::Duration::ZERO, || {
        host.reconcile_workspace_roots_blocking(&workspace.workspace_id, false, "op")
    })?;
    assert_eq!(git_fail.summary.failed, 0);
    assert_eq!(item_of(&git_fail, "r-drift").outcome, Outcome::Uncertain);
    assert!(
        item_of(&git_fail, "r-drift")
            .evidence
            .starts_with("git_probe_failed:"),
        "git failure evidence: {}",
        item_of(&git_fail, "r-drift").evidence
    );

    // 9. Drift between preview (r-drift was Eligible) and apply: plain directory appears at wt_drift.
    std::fs::create_dir(&wt_drift)?;
    std::fs::write(wt_drift.join("sentinel-drift.txt"), "drift-sentinel")?;

    let applied = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), true, "op".into())
        .await?;
    assert_eq!(applied.summary.archived, 0);
    assert_eq!(applied.summary.failed, 0);
    assert_eq!(item_of(&applied, "r-drift").outcome, Outcome::Uncertain);
    assert!(item_of(&applied, "r-drift")
        .evidence
        .starts_with("checkout_identity_mismatch (path_replaced_unregistered):"));

    // All sentinels, original registrations, Git inventory, and branches remain completely intact.
    assert_eq!(
        std::fs::read_to_string(wt_moved_dest.join("sentinel-moved.txt"))?,
        "moved-sentinel"
    );
    assert!(!wt_moved_orig.exists());
    assert_eq!(
        std::fs::read_to_string(wt_recreated.join("sentinel-recreated.txt"))?,
        "recreated-sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(wt_plain_replaced.join("sentinel-plain.txt"))?,
        "plain-sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(wt_drift.join("sentinel-drift.txt"))?,
        "drift-sentinel"
    );
    for (id, original) in [
        ("r-lingering", &r_lingering),
        ("r-moved", &r_moved),
        ("r-recreated", &r_recreated),
        ("r-plain", &r_plain),
        ("r-drift", &r_drift),
        ("r-perm", &r_perm),
    ] {
        assert_eq!(
            db.execution_root_entries().get(id)?.as_ref(),
            Some(original)
        );
    }
    assert_eq!(
        git(&repo, &["worktree", "list", "--porcelain"])?,
        git_inventory_snapshot
    );
    assert_eq!(git(&repo, &["show-ref", "--heads"])?, git_branches_snapshot);
    Ok(())
}
