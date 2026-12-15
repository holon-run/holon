//! Explicit operator reconciliation. Only the durable registry changes; the
//! filesystem and fresh Git inventory provide evidence, never cleanup targets.

use anyhow::{ensure, Context, Result};
use holon_domain::{
    AuditEvent, WorkspaceEntry, WorkspaceReconcileOutcome as Outcome, WorkspaceReconcileReport,
    WorkspaceReconcileRoot, WorkspaceReconcileSummary,
};
use serde_json::json;

use crate::{
    host::RuntimeHost,
    runtime::worktree_evidence::{
        archive_absent, checkout_mismatch, has_registered_repository_identity, path_is_absent,
        require_double_absent, require_legacy_absence, REPOSITORY_IDENTITY_UNPROVEN,
    },
    runtime_db::workspace_reconciliation::ReconciliationReferences,
    system::WorkspaceProjectionKind,
};

const DOUBLE_ABSENCE: &str = "registered path has no directory entry and fresh inventory of the verified repository contains neither that path nor its worktree administration";
const RESOLVE_REFERENCES: &str = "Have the holder release the occupancy or switch roots, or wait for the referencing task to reach a terminal state; then retry.";
const RETRY: &str = "Inspect the failure and rerun reconciliation for this workspace.";

impl RuntimeHost {
    pub async fn reconcile_workspace_roots(
        &self,
        workspace_id: String,
        apply: bool,
        principal_id: String,
    ) -> Result<WorkspaceReconcileReport> {
        let host = self.clone();
        let reconcile = async move {
            tokio::task::spawn_blocking(move || {
                host.reconcile_workspace_roots_blocking(&workspace_id, apply, &principal_id)
            })
            .await
            .context("workspace reconciliation worker failed")?
        };
        if apply {
            self.run_owned_external_mutation(reconcile).await
        } else {
            reconcile.await
        }
    }

    fn reconcile_workspace_roots_blocking(
        &self,
        workspace_id: &str,
        apply: bool,
        principal_id: &str,
    ) -> Result<WorkspaceReconcileReport> {
        ensure!(
            !workspace_id.is_empty() && workspace_id == workspace_id.trim(),
            "an exact workspace ID is required"
        );
        let db = self.runtime_db();
        let (workspace, root_ids) = db.workspace_reconciliation_scope(workspace_id)?;
        let started = AuditEvent::legacy(
            "workspace_reconciliation_started",
            json!({
                "workspace_id": workspace_id,
                "principal_id": principal_id,
                "candidate_count": root_ids.len(),
            }),
        );
        let batch_id = started.id.clone();
        if apply {
            db.audit_events().append(None, &started)?;
        }
        let mut report = WorkspaceReconcileReport {
            batch_id,
            workspace_id: workspace_id.to_string(),
            applied: apply,
            summary: WorkspaceReconcileSummary::default(),
            roots: Vec::with_capacity(root_ids.len()),
        };
        for id in root_ids {
            let mut item = WorkspaceReconcileRoot {
                execution_root_id: id,
                outcome: Outcome::Failed,
                evidence: String::new(),
                next_step: RETRY.to_string(),
                released_occupancy_ids: Vec::new(),
            };
            if let Err(error) = self.reconcile_root(&workspace, &report.batch_id, apply, &mut item)
            {
                item.evidence = format!("{error:#}");
            }
            *match item.outcome {
                Outcome::Eligible => &mut report.summary.eligible,
                Outcome::Archived => &mut report.summary.archived,
                Outcome::AlreadyRemoved => &mut report.summary.already_removed,
                Outcome::Present => &mut report.summary.present,
                Outcome::Referenced => &mut report.summary.referenced,
                Outcome::RepositoryIdentityUnproven => {
                    &mut report.summary.repository_identity_unproven
                }
                Outcome::Uncertain => &mut report.summary.uncertain,
                Outcome::Failed => &mut report.summary.failed,
            } += 1;
            report.roots.push(item);
        }
        if apply {
            db.audit_events()
                .append(
                    None,
                    &AuditEvent::legacy(
                        "workspace_reconciliation_finished",
                        json!({
                            "principal_id": principal_id,
                            "report": report,
                        }),
                    ),
                )
                .with_context(|| {
                    format!(
                        "could not record summary for batch {}; rerun this workspace to check committed registrations",
                        report.batch_id
                    )
                })?;
        }
        Ok(report)
    }

    fn reconcile_root(
        &self,
        workspace: &WorkspaceEntry,
        batch_id: &str,
        apply: bool,
        item: &mut WorkspaceReconcileRoot,
    ) -> Result<()> {
        let db = self.runtime_db();
        // The apply path reads the root and all evidence from scratch, under
        // the same per-ID fence used by workspace switching and removal.
        let _lease = if apply {
            match self.acquire_workspace_reconciliation_lease(&item.execution_root_id) {
                Ok(lease) => Some(lease),
                Err(error) => {
                    report(
                        item,
                        Outcome::Referenced,
                        error.to_string(),
                        "Wait for the other cleanup to finish, then retry.",
                    );
                    return Ok(());
                }
            }
        } else {
            None
        };
        let root = db
            .execution_root_entries()
            .get(&item.execution_root_id)?
            .context("root disappeared from the registry during reconciliation")?;
        ensure!(
            root.execution_root_id == item.execution_root_id
                && root.workspace_id == workspace.workspace_id
                && root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot,
            "root no longer matches the requested workspace and kind"
        );
        if let Some(removed_at) = root.removed_at {
            report(
                item,
                Outcome::AlreadyRemoved,
                format!("registry tombstone written at {removed_at}"),
                "No action.",
            );
            return Ok(());
        }
        let legacy = !has_registered_repository_identity(&root);
        if legacy && !matches!(path_is_absent(&root), Ok(true)) {
            report(
                item,
                Outcome::RepositoryIdentityUnproven,
                REPOSITORY_IDENTITY_UNPROVEN,
                "Do not remove the checkout. For a blocked deletion ask the operator to use holon agent delete <agent> --resolve quarantine-worktree --execution-root-id <id>.",
            );
            return Ok(());
        }
        let inspection_hint = "Inspect the registered path and repository identity; do not prune or force removal based on this report.";
        match path_is_absent(&root) {
            Ok(true) => {}
            Ok(false) => {
                if let Some(mismatch) = checkout_mismatch(workspace, &root)? {
                    report(item, Outcome::Uncertain, format!("checkout_identity_mismatch: {mismatch}"),
                        "Preserve the checkout. For a deleted holder ask the operator to use holon agent delete <agent> --resolve quarantine-worktree --execution-root-id <id>.");
                    return Ok(());
                }
                report(
                    item,
                    Outcome::Present,
                    "the registered directory still exists",
                    "Leave this registration alone or use the normal worktree removal workflow.",
                );
                return Ok(());
            }
            Err(error) => {
                report(
                    item,
                    Outcome::Uncertain,
                    format!("{error:#}"),
                    inspection_hint,
                );
                return Ok(());
            }
        }
        let absence = || {
            if legacy {
                require_legacy_absence(&db.workspace_entries().latest_all()?, &root)
            } else {
                require_double_absent(workspace, &root)
            }
        };
        if let Err(error) = absence() {
            report(
                item,
                Outcome::Uncertain,
                format!("{error:#}"),
                inspection_hint,
            );
            return Ok(());
        }
        let absence_evidence = if legacy {
            "legacy registration: no directory entry and no matching path in any registered repository inventory"
        } else {
            DOUBLE_ABSENCE
        };
        let references = if apply {
            db.release_reconciliation_occupancies(workspace, &root, batch_id)?
        } else {
            db.preview_reconciliation_references(workspace, &root)?
        };
        match references {
            ReconciliationReferences::Blocked(reason) => {
                report(
                    item,
                    Outcome::Referenced,
                    format!("{absence_evidence}; {reason}"),
                    RESOLVE_REFERENCES,
                );
            }
            ReconciliationReferences::Quiet(proven) if apply => {
                item.released_occupancy_ids = proven
                    .into_iter()
                    .map(|proof| proof.record.occupancy_id)
                    .collect();
                // Archive has its own double-absence recheck and atomic
                // stale-registration/live-reference guards.
                if legacy {
                    absence()?;
                    db.execution_root_entries()
                        .archive_worktree_if_current_with_task(&root, None)?;
                } else {
                    archive_absent(db, workspace, &root)?;
                }
                report(
                    item,
                    Outcome::Archived,
                    format!("{absence_evidence}; only the registry was changed"),
                    "No action.",
                );
            }
            ReconciliationReferences::Quiet(proven) => {
                if proven.is_empty() {
                    db.execution_root_entries()
                        .check_worktree_retirable(&root)?;
                }
                let evidence = if proven.is_empty() {
                    format!("{absence_evidence}; no live references")
                } else {
                    let ids = proven
                        .iter()
                        .map(|proof| proof.record.occupancy_id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{absence_evidence}; terminal-holder evidence for occupancy IDs {ids}")
                };
                report(
                    item,
                    Outcome::Eligible,
                    evidence,
                    "Run with --apply to recheck live evidence and archive the registration.",
                );
            }
        }
        Ok(())
    }
}

fn report(
    item: &mut WorkspaceReconcileRoot,
    outcome: Outcome,
    evidence: impl Into<String>,
    next_step: &str,
) {
    item.outcome = outcome;
    item.evidence = evidence.into();
    item.next_step = next_step.to_string();
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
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
}
