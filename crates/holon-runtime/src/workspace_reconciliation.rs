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
        require_double_absent, require_legacy_absence, PreviewWorktreeEvidence,
        REPOSITORY_IDENTITY_UNPROVEN,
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
        let mut preview_evidence = (!apply).then(PreviewWorktreeEvidence::new);
        let mut preview_workspaces: Option<Vec<WorkspaceEntry>> = None;
        for id in root_ids {
            let mut item = WorkspaceReconcileRoot {
                execution_root_id: id,
                outcome: Outcome::Failed,
                evidence: String::new(),
                next_step: RETRY.to_string(),
                released_occupancy_ids: Vec::new(),
            };
            if let Err(error) = self.reconcile_root(
                &workspace,
                &report.batch_id,
                apply,
                preview_evidence.as_mut(),
                (!apply).then_some(&mut preview_workspaces),
                &mut item,
            ) {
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
        mut preview_evidence: Option<&mut PreviewWorktreeEvidence>,
        mut preview_workspaces: Option<&mut Option<Vec<WorkspaceEntry>>>,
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
                let mismatch = if let Some(cache) = preview_evidence.as_deref_mut() {
                    cache.checkout_mismatch(workspace, &root)?
                } else {
                    checkout_mismatch(workspace, &root)?
                };
                if let Some(mismatch) = mismatch {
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
        let absence_result = if let Some(cache) = preview_evidence.as_deref_mut() {
            if legacy {
                let workspaces = match preview_workspaces.as_deref_mut() {
                    Some(slot) => {
                        if slot.is_none() {
                            *slot = Some(db.workspace_entries().latest_all()?);
                        }
                        slot.as_deref().unwrap()
                    }
                    None => unreachable!("preview workspaces cache is required in preview mode"),
                };
                cache.require_legacy_absence(workspaces, &root)
            } else {
                cache.require_double_absent(workspace, &root)
            }
        } else if legacy {
            require_legacy_absence(&db.workspace_entries().latest_all()?, &root)
        } else {
            require_double_absent(workspace, &root)
        };
        if let Err(error) = absence_result {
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
        let runtime_absent = |agent_id: &str| self.deletion_runtime_absent_try(agent_id);
        let references = if apply {
            db.release_reconciliation_occupancies_with_runtime_check(
                workspace,
                &root,
                batch_id,
                runtime_absent,
            )?
        } else {
            db.preview_reconciliation_references_with_runtime_check(
                workspace,
                &root,
                runtime_absent,
            )?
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
            ReconciliationReferences::Quiet {
                occupancies: proven,
                deleting_projections,
            } if apply => {
                item.released_occupancy_ids = proven
                    .into_iter()
                    .map(|proof| proof.record.occupancy_id)
                    .collect();
                // Archive has its own double-absence recheck and atomic
                // stale-registration/live-reference guards.
                if legacy {
                    require_legacy_absence(&db.workspace_entries().latest_all()?, &root)?;
                    db.execution_root_entries()
                        .archive_worktree_if_current_with_task(&root, None)?;
                } else {
                    archive_absent(db, workspace, &root)?;
                }
                let next_step = if let Some(holder) = deleting_projections.first() {
                    format!(
                        "Registration archived; to continue the parked deletion job run: \
                         holon agent delete {} --resolve reverify-workspace --expected-incarnation {} --deletion-id {}",
                        holder.agent_id, holder.incarnation, holder.deletion_id
                    )
                } else {
                    "No action.".to_string()
                };
                report(
                    item,
                    Outcome::Archived,
                    format!("{absence_evidence}; only the registry was changed"),
                    &next_step,
                );
            }
            ReconciliationReferences::Quiet {
                occupancies: proven,
                deleting_projections,
            } => {
                if proven.is_empty() && deleting_projections.is_empty() {
                    db.execution_root_entries()
                        .check_worktree_retirable(&root)?;
                }
                let evidence = if proven.is_empty() && deleting_projections.is_empty() {
                    format!("{absence_evidence}; no live references")
                } else {
                    let mut parts = Vec::new();
                    if !proven.is_empty() {
                        let ids = proven
                            .iter()
                            .map(|proof| proof.record.occupancy_id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        parts.push(format!("terminal-holder evidence for occupancy IDs {ids}"));
                    }
                    if !deleting_projections.is_empty() {
                        let holders = deleting_projections
                            .iter()
                            .map(|p| format!("{} (deletion {})", p.agent_id, p.deletion_id))
                            .collect::<Vec<_>>()
                            .join(", ");
                        parts.push(format!(
                            "settled unloaded Deleting holder passive projection for {holders}"
                        ));
                    }
                    format!("{absence_evidence}; {}", parts.join("; "))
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
mod tests;
