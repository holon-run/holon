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
    host_registry::CheckoutFenceTarget,
    runtime::{
        workspace::WorktreeCleanupAllowance,
        worktree_evidence::{
            archive_absent_with_real_references, archive_legacy_absent_with_real_references,
            classify_evidence_error, has_registered_repository_identity,
            ordinary_directory_classified, probe_worktree, require_legacy_absence, PathProbeError,
            PreviewWorktreeEvidence, WorktreeProbe, REPOSITORY_IDENTITY_UNPROVEN,
        },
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
        // `#5841`'s per-real-checkout fence (including symlink aliases), and
        // snapshots live executions atomically under that fence.
        let (_lease, live_executions) = if apply {
            match self.acquire_workspace_reconciliation_lease_with_live_executions(
                &item.execution_root_id,
            ) {
                Ok((lease, live_executions)) => (Some(lease), live_executions),
                Err(error) => {
                    report(
                        item,
                        Outcome::Referenced,
                        format!("pending_operation: {error}"),
                        "Wait for the other cleanup or admission to finish, then retry.",
                    );
                    return Ok(());
                }
            }
        } else {
            if self.has_active_cleanup_lease(&CheckoutFenceTarget::from_root_id(
                &item.execution_root_id,
            )) {
                report(
                    item,
                    Outcome::Referenced,
                    "pending_operation: execution root has an active cleanup lease in progress",
                    "Wait for the other cleanup to finish, then retry.",
                );
                return Ok(());
            }
            (None, self.live_execution_observations())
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
                format!(
                    "registry tombstone written at {removed_at}; archival does not attest physical removal"
                ),
                "No action.",
            );
            return Ok(());
        }
        let legacy = !has_registered_repository_identity(&root);
        let inspection_hint = "Inspect the registered path and repository identity; do not prune or force removal based on this report.";
        if legacy {
            match ordinary_directory_classified(&root.filesystem_path) {
                Ok(Some(_)) => {
                    report(
                        item,
                        Outcome::RepositoryIdentityUnproven,
                        REPOSITORY_IDENTITY_UNPROVEN,
                        "Do not remove the checkout. For a blocked deletion ask the operator to use holon agent delete <agent> --resolve quarantine-worktree --execution-root-id <id>.",
                    );
                    return Ok(());
                }
                Err(PathProbeError::PermissionDenied(detail)) => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("permission_denied: {detail}"),
                        "Restore filesystem permissions and rerun reconciliation; do not infer absence from permission errors.",
                    );
                    return Ok(());
                }
                Err(PathProbeError::NotDirectory(detail)) => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("path_not_directory: {detail}"),
                        inspection_hint,
                    );
                    return Ok(());
                }
                Err(PathProbeError::Io(detail)) => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("mount_or_repository_uncertain: {detail}"),
                        "Verify that the registered path and mountpoint are reachable, then rerun reconciliation.",
                    );
                    return Ok(());
                }
                Ok(None) => {}
            }
            let absence_result = if let Some(cache) = preview_evidence.as_deref_mut() {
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
                require_legacy_absence(&db.workspace_entries().latest_all()?, &root)
            };
            if let Err(error) = absence_result {
                let detail = format!("{error:#}");
                let classified = if detail.contains("still lists this checkout")
                    || detail.contains("worktree administration still exists")
                {
                    format!("path_absent_git_listed: {detail}")
                } else if detail.contains("incomplete generation or removal intent") {
                    format!("pending_operation: {detail}")
                } else {
                    match classify_evidence_error(&error) {
                        WorktreeProbe::PermissionDenied { detail } => {
                            format!("permission_denied: {detail}")
                        }
                        WorktreeProbe::MountOrRepositoryUncertain { detail } => {
                            format!("mount_or_repository_uncertain: {detail}")
                        }
                        WorktreeProbe::NotDirectory { detail } => {
                            format!("path_not_directory: {detail}")
                        }
                        WorktreeProbe::GitProbeFailed { detail } => {
                            format!("git_probe_failed: {detail}")
                        }
                        _ => detail,
                    }
                };
                report(item, Outcome::Uncertain, classified, inspection_hint);
                return Ok(());
            }
        } else {
            let probe = if let Some(cache) = preview_evidence.as_deref_mut() {
                cache.probe_worktree(workspace, &root)
            } else {
                probe_worktree(workspace, &root)
            };
            match probe {
                WorktreeProbe::DoubleAbsent => {}
                WorktreeProbe::Verified => {
                    report(
                        item,
                        Outcome::Present,
                        "the registered directory still exists",
                        "Leave this registration alone or use the normal worktree removal workflow.",
                    );
                    return Ok(());
                }
                WorktreeProbe::PathAbsentGitListed { detail } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("path_absent_git_listed: {detail}"),
                        "Preserve evidence; do not prune or delete branches automatically. Inspect Git worktree state and switch or detach before manual cleanup.",
                    );
                    return Ok(());
                }
                WorktreeProbe::Moved { detail, .. } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("worktree_moved: {detail}"),
                        "Do not follow or archive the moved worktree automatically; inspect the new location and explicitly switch or re-register if intended.",
                    );
                    return Ok(());
                }
                WorktreeProbe::ReplacedOrMismatched { kind, detail, .. } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("checkout_identity_mismatch ({kind}): {detail}"),
                        "Preserve the checkout at the registered path; do not follow or archive under the old identity. For a deleted holder ask the operator to use holon agent delete <agent> --resolve quarantine-worktree --execution-root-id <id>.",
                    );
                    return Ok(());
                }
                WorktreeProbe::NotDirectory { detail } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("path_not_directory: {detail}"),
                        inspection_hint,
                    );
                    return Ok(());
                }
                WorktreeProbe::PermissionDenied { detail } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("permission_denied: {detail}"),
                        "Restore filesystem/repository permissions and rerun reconciliation; do not infer absence from permission errors.",
                    );
                    return Ok(());
                }
                WorktreeProbe::MountOrRepositoryUncertain { detail } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("mount_or_repository_uncertain: {detail}"),
                        "Verify that the original repository and mountpoint are reachable and unchanged, then rerun reconciliation.",
                    );
                    return Ok(());
                }
                WorktreeProbe::GitProbeFailed { detail } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("git_probe_failed: {detail}"),
                        "Resolve the Git inspection failure and rerun reconciliation; do not infer absence from a failed probe.",
                    );
                    return Ok(());
                }
                WorktreeProbe::PendingOperation { detail } => {
                    report(
                        item,
                        Outcome::Uncertain,
                        format!("pending_operation: {detail}"),
                        "Wait for or resolve the pending removal operation, then rerun reconciliation.",
                    );
                    return Ok(());
                }
                WorktreeProbe::RepositoryIdentityUnproven => {
                    report(
                        item,
                        Outcome::RepositoryIdentityUnproven,
                        REPOSITORY_IDENTITY_UNPROVEN,
                        "Do not remove the checkout. For a blocked deletion ask the operator to use holon agent delete <agent> --resolve quarantine-worktree --execution-root-id <id>.",
                    );
                    return Ok(());
                }
            }
        }
        let absence_evidence = if legacy {
            "legacy registration: no directory entry and no matching path in any registered repository inventory"
        } else {
            DOUBLE_ABSENCE
        };
        let runtime_absent = |agent_id: &str| self.deletion_runtime_absent_try(agent_id);
        let references = if apply {
            db.release_reconciliation_occupancies_with_live_executions(
                workspace,
                &root,
                batch_id,
                &live_executions,
                runtime_absent,
            )?
        } else {
            db.preview_reconciliation_references_with_live_executions(
                workspace,
                &root,
                &live_executions,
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
            ReconciliationReferences::PendingOperation(reason) => {
                report(
                    item,
                    Outcome::Referenced,
                    format!("{absence_evidence}; {reason}"),
                    "Wait for the pending operation to settle, then retry.",
                );
            }
            ReconciliationReferences::Ambiguous(reason) => {
                report(
                    item,
                    Outcome::Uncertain,
                    format!("{absence_evidence}; {reason}"),
                    "Resolve the competing active registration explicitly before archiving; do not guess ownership from the path.",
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
                // Archive re-verifies fresh double-absence and atomic `#5841`
                // real-reference/stale-registration guards under the cleanup lease.
                if legacy {
                    archive_legacy_absent_with_real_references(
                        db,
                        &db.workspace_entries().latest_all()?,
                        &root,
                        &live_executions,
                    )?;
                } else {
                    archive_absent_with_real_references(db, workspace, &root, &live_executions)?;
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
                    format!(
                        "{absence_evidence}; only the registry was changed (does not attest physical removal or mutate Git/filesystem)"
                    ),
                    &next_step,
                );
            }
            ReconciliationReferences::Quiet {
                occupancies: proven,
                deleting_projections,
            } => {
                if proven.is_empty() && deleting_projections.is_empty() {
                    db.execution_root_entries().check_worktree_real_references(
                        &root,
                        &live_executions,
                        WorktreeCleanupAllowance::None,
                    )?;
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
