use std::path::Path;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use holon_domain::{
    AgentDeletionJob, AgentDeletionPhase, AgentDeletionStatus, AgentIdentityRecord,
    AgentRegistryStatus, AuditEvent, ExecutionRootEntry, WorkspaceEntry, WorkspaceOccupancyRecord,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::runtime::workspace::{
    normalize_or_raw, path_matches_checkout, query_workspace_usage_on,
    WorkspaceExecutionObservation, WorkspaceUsageQuery, WorkspaceUsageReason,
};

use super::{
    agent_deletion_cleanup::conflict_resolution::{
        detach_deleting_projection_for_reconciliation_tx, verify_deleting_projection_detachable_on,
        ProvenDeletingProjection,
    },
    evidence::append_audit_event_tx,
    repositories::timestamp,
    RuntimeDb,
};

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;

pub(crate) enum ReconciliationReferences {
    Blocked(String),
    Ambiguous(String),
    PendingOperation(String),
    Quiet {
        occupancies: Vec<ProvenOccupancy>,
        deleting_projections: Vec<ProvenDeletingProjection>,
    },
}

pub(crate) struct ProvenOccupancy {
    pub(crate) record: WorkspaceOccupancyRecord,
    identity: AgentIdentityRecord,
    job: AgentDeletionJob,
}

impl RuntimeDb {
    pub(crate) fn workspace_reconciliation_scope(
        &self,
        workspace_id: &str,
    ) -> Result<(WorkspaceEntry, Vec<String>)> {
        self.with_read(|connection| {
            let workspace = workspace_on(connection, workspace_id)?;
            let mut select = connection.prepare(
                "SELECT execution_root_id FROM execution_root_entries
                 WHERE workspace_id = ?1 AND root_kind = 'git_worktree_root'
                 ORDER BY created_at ASC, execution_root_id ASC",
            )?;
            let roots = select
                .query_map([workspace_id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok((workspace, roots))
        })
    }

    #[cfg(test)]
    pub(crate) fn preview_reconciliation_references(
        &self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
    ) -> Result<ReconciliationReferences> {
        self.preview_reconciliation_references_with_live_executions(workspace, root, &[], |_| false)
    }

    #[allow(dead_code)]
    pub(crate) fn preview_reconciliation_references_with_runtime_check(
        &self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
        runtime_absent: impl Fn(&str) -> bool,
    ) -> Result<ReconciliationReferences> {
        self.preview_reconciliation_references_with_live_executions(
            workspace,
            root,
            &[],
            runtime_absent,
        )
    }

    pub(crate) fn preview_reconciliation_references_with_live_executions(
        &self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
        live_executions: &[WorkspaceExecutionObservation],
        runtime_absent: impl Fn(&str) -> bool,
    ) -> Result<ReconciliationReferences> {
        self.with_read(|connection| {
            references_on(
                connection,
                workspace,
                root,
                live_executions,
                &runtime_absent,
            )
        })
    }

    /// Validate terminal identity, row identity, and absence of live
    /// references in the same writer transaction as the release and its audit.
    /// Must be called under the root cleanup lease after double-absence proof.
    #[cfg(test)]
    pub(crate) fn release_reconciliation_occupancies(
        &self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
        batch_id: &str,
    ) -> Result<ReconciliationReferences> {
        self.release_reconciliation_occupancies_with_live_executions(
            workspace,
            root,
            batch_id,
            &[],
            |_| false,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn release_reconciliation_occupancies_with_runtime_check(
        &self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
        batch_id: &str,
        runtime_absent: impl Fn(&str) -> bool,
    ) -> Result<ReconciliationReferences> {
        self.release_reconciliation_occupancies_with_live_executions(
            workspace,
            root,
            batch_id,
            &[],
            runtime_absent,
        )
    }

    pub(crate) fn release_reconciliation_occupancies_with_live_executions(
        &self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
        batch_id: &str,
        live_executions: &[WorkspaceExecutionObservation],
        runtime_absent: impl Fn(&str) -> bool,
    ) -> Result<ReconciliationReferences> {
        self.transaction(|tx| {
            let references = references_on(tx, workspace, root, live_executions, &runtime_absent)?;
            let ReconciliationReferences::Quiet {
                occupancies: proven,
                deleting_projections,
            } = &references
            else {
                return Ok(references);
            };
            for projection in deleting_projections {
                detach_deleting_projection_for_reconciliation_tx(tx, root, projection, batch_id)?;
            }
            if proven.is_empty() {
                return Ok(references);
            }

            let now = Utc::now();
            let mut details: Vec<Value> = Vec::new();
            for proof in proven {
                let mut record = proof.record.clone();
                record.released_at = Some(now);
                let changed = tx.execute(
                    "UPDATE workspace_occupancies SET released_at = ?1, payload_json = ?2
                     WHERE occupancy_id = ?3 AND execution_root_id = ?4
                       AND workspace_id = ?5 AND holder_agent_id = ?6 AND released_at IS NULL",
                    params![
                        timestamp(now),
                        serde_json::to_string(&record)?,
                        record.occupancy_id,
                        root.execution_root_id,
                        workspace.workspace_id,
                        record.holder_agent_id
                    ],
                )?;
                ensure!(changed == 1, "occupancy changed before audited release");
                details.push(json!({
                    "occupancy_id": record.occupancy_id,
                    "holder_agent_id": record.holder_agent_id,
                    "identity_revision": proof.identity.revision,
                    "incarnation": proof.identity.incarnation,
                    "deletion_id": proof.job.deletion_id,
                    "deletion_completed_at": proof.job.completed_at,
                }));
            }
            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "workspace_reconciliation_occupancies_released",
                    json!({
                        "batch_id": batch_id,
                        "workspace_id": workspace.workspace_id,
                        "execution_root_id": root.execution_root_id,
                        "released": details,
                    }),
                ),
            )?;
            Ok(references)
        })
    }
}

fn workspace_on(connection: &Connection, workspace_id: &str) -> Result<WorkspaceEntry> {
    let payload: String = connection
        .query_row(
            "SELECT payload_json FROM workspace_entries WHERE workspace_id = ?1",
            [workspace_id],
            |row| row.get(0),
        )
        .optional()?
        .context("unknown workspace ID")?;
    let workspace: WorkspaceEntry = serde_json::from_str(&payload)?;
    ensure!(
        workspace.workspace_id == workspace_id
            && workspace.workspace_kind.as_deref() != Some("agent_home"),
        "workspace is not a registered project workspace"
    );
    Ok(workspace)
}

fn references_on(
    connection: &Connection,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    live_executions: &[WorkspaceExecutionObservation],
    runtime_absent: &dyn Fn(&str) -> bool,
) -> Result<ReconciliationReferences> {
    let root_id = &root.execution_root_id;
    ensure!(
        workspace_on(connection, &workspace.workspace_id)? == *workspace,
        "workspace changed during reconciliation"
    );
    let payload: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM execution_root_entries
         WHERE execution_root_id = ?1 AND workspace_id = ?2 AND removed_at IS NULL",
            params![root_id, workspace.workspace_id],
            |row| row.get(0),
        )
        .optional()?;
    let current = payload
        .as_deref()
        .map(holon_storage::workspace_context::decode_execution_root_entry_payload)
        .transpose()?;
    ensure!(
        current.as_ref() == Some(root),
        "root registration changed during reconciliation"
    );

    // Reject competing active registrations pointing at or inside the same
    // checkout path (including symlink aliases) before archiving.
    {
        let mut competing_stmt = connection.prepare(
            "SELECT execution_root_id, filesystem_path
             FROM execution_root_entries
             WHERE execution_root_id != ?1 AND removed_at IS NULL
             ORDER BY execution_root_id",
        )?;
        let mut rows = competing_stmt.query([root_id])?;
        while let Some(row) = rows.next()? {
            let other_id: String = row.get(0)?;
            let other_path: String = row.get(1)?;
            let other_path = Path::new(&other_path);
            if path_matches_checkout(other_path, &root.filesystem_path)
                || path_matches_checkout(&root.filesystem_path, other_path)
            {
                return Ok(ReconciliationReferences::Ambiguous(format!(
                    "ambiguous_registration: competing active execution root `{other_id}` references the same checkout path"
                )));
            }
        }
    }

    // Reject while a decoupled deletion-resource disposal attempt is still
    // pending or checking for this root.
    let has_pending_disposal: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM deletion_resources
             WHERE execution_root_id = ?1
               AND status IN ('pending', 'checking')
         )",
        [root_id],
        |row| row.get(0),
    )?;
    if has_pending_disposal {
        return Ok(ReconciliationReferences::PendingOperation(
            "pending_operation: a deletion resource disposal attempt is still pending or checking for this root".to_string(),
        ));
    }

    let path = root
        .filesystem_path
        .to_str()
        .context("non-UTF-8 worktree path")?;
    let has_nonterminal_task: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks
         WHERE status NOT IN ('completed','failed','cancelled')
           AND (
             json_extract(payload_json, '$.detail.execution_root_id') = ?1
             OR json_extract(payload_json, '$.detail.workdir') = ?2
             OR instr(json_extract(payload_json, '$.detail.workdir'), ?2 || '/') = 1
             OR json_extract(payload_json, '$.detail.worktree.registration.execution_root_id') = ?1
             OR json_extract(payload_json, '$.detail.worktree.worktree_path') = ?2
             OR instr(json_extract(payload_json, '$.detail.worktree.worktree_path'), ?2 || '/') = 1
           ))",
        params![root_id, path],
        |row| row.get(0),
    )?;
    if has_nonterminal_task {
        return Ok(ReconciliationReferences::Blocked(
            "a projection, legacy session, or nonterminal task references the root".to_string(),
        ));
    }

    let mut state_stmt = connection.prepare(
        "SELECT agent_id FROM agent_states
         WHERE json_extract(payload_json, '$.active_workspace_entry.execution_root_id') = ?1
            OR json_extract(payload_json, '$.active_workspace_entry.execution_root') = ?2
            OR json_extract(payload_json, '$.worktree_session.worktree_path') = ?2
            OR instr(json_extract(payload_json, '$.worktree_session.worktree_path'), ?2 || '/') = 1
         ORDER BY agent_id",
    )?;
    let referencing_agents = state_stmt
        .query_map(params![root_id, path], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut deleting_projections = Vec::new();
    for holder in referencing_agents {
        let Some(proof) = verify_deleting_projection_detachable_on(
            connection,
            root,
            &holder,
            runtime_absent(&holder),
        )?
        else {
            return Ok(ReconciliationReferences::Blocked(
                "a projection, legacy session, or nonterminal task references the root".to_string(),
            ));
        };
        deleting_projections.push(proof);
    }

    // Apply `#5840`/`#5841` derived real-reference protection in the same
    // SQLite snapshot (live executions, durable runs/turns/attempts/pending
    // tools, symlink-aliased selections/tasks, and incomplete usage views).
    let usage_query =
        WorkspaceUsageQuery::for_workspace(&root.workspace_id).with_execution_root(root_id);
    let usage_view = query_workspace_usage_on(connection, &usage_query, live_executions)?;
    if let Some(uncertainty) = usage_view.uncertainties.first() {
        return Ok(ReconciliationReferences::Blocked(format!(
            "incomplete or uncertain live reference evidence: {uncertainty:?}"
        )));
    }
    for holder in &usage_view.holders {
        for reason in &holder.reasons {
            let exempt_deleting_projection = deleting_projections.iter().any(|proj| {
                holder.holder.agent_id == proj.agent_id
                    && holder.holder.incarnation == Some(proj.incarnation)
                    && match reason {
                        WorkspaceUsageReason::ActiveSelection {
                            execution_root_id, ..
                        } => execution_root_id == root_id,
                        WorkspaceUsageReason::LegacyWorktreeSession { worktree_path } => {
                            normalize_or_raw(worktree_path)
                                == normalize_or_raw(&root.filesystem_path)
                        }
                        _ => false,
                    }
            });
            if !exempt_deleting_projection {
                return Ok(ReconciliationReferences::Blocked(format!(
                    "live reference held by `{}` ({reason:?})",
                    holder.holder.agent_id
                )));
            }
        }
    }

    let mut statement = connection.prepare(
        "SELECT occupancy_id, holder_agent_id, workspace_id, payload_json
         FROM workspace_occupancies
         WHERE execution_root_id = ?1 AND released_at IS NULL ORDER BY occupancy_id",
    )?;
    let mut rows = statement.query([root_id])?;
    let mut proven = Vec::new();
    while let Some(row) = rows.next()? {
        let occupancy_id: String = row.get(0)?;
        let holder: String = row.get(1)?;
        let workspace_id: String = row.get(2)?;
        let record =
            super::repositories::decode_workspace_occupancy_payload(row.get_ref(3)?.as_str()?)?;
        ensure!(
            record.occupancy_id == occupancy_id
                && record.holder_agent_id == holder
                && record.workspace_id == workspace_id
                && workspace_id == workspace.workspace_id
                && record.execution_root_id == *root_id
                && record.released_at.is_none(),
            "occupancy registration is inconsistent"
        );
        let Some((identity, job)) = terminal_holder_on(connection, &record)? else {
            return Ok(ReconciliationReferences::Blocked(format!(
                "occupancy {occupancy_id} held by {holder}: authoritative terminal and no-reference proof unavailable"
            )));
        };
        proven.push(ProvenOccupancy {
            record,
            identity,
            job,
        });
    }
    Ok(ReconciliationReferences::Quiet {
        occupancies: proven,
        deleting_projections,
    })
}

fn terminal_holder_on(
    connection: &Connection,
    record: &WorkspaceOccupancyRecord,
) -> Result<Option<(AgentIdentityRecord, AgentDeletionJob)>> {
    // A tombstone alone (or elapsed time) is not proof of quiescence. Require
    // a completed deletion for the current identity; a reused/missing identity
    // or an abandoned/incomplete cleanup fails closed.
    let holder = &record.holder_agent_id;
    let result: Option<(String, String)> = connection
        .query_row(
            "SELECT i.payload_json, j.payload_json
         FROM agent_identities i JOIN agent_deletion_jobs j ON j.agent_id = i.agent_id
         WHERE i.agent_id = ?1 AND i.status = 'deleted'
           AND j.status = 'completed' AND j.phase = 'finalize' AND j.completed_at IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM agent_states WHERE agent_id = ?1)
           AND NOT EXISTS(SELECT 1 FROM tasks
               WHERE status NOT IN ('completed','failed','cancelled')
                 AND (owner_agent_id = ?1 OR parent_agent_id = ?1 OR child_agent_id = ?1))",
            [holder],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((identity, job)) = result else {
        return Ok(None);
    };
    let identity: AgentIdentityRecord = serde_json::from_str(&identity)?;
    let job: AgentDeletionJob = serde_json::from_str(&job)?;
    let current_generation = identity.agent_id == *holder
        && job.agent_id == *holder
        && identity.status == AgentRegistryStatus::Deleted
        && job.status == AgentDeletionStatus::Completed
        && job.phase == AgentDeletionPhase::Finalize
        && job.expected_identity_revision < identity.revision
        && identity.created_at <= record.acquired_at
        && record.acquired_at <= job.created_at
        && identity
            .deleted_at
            .zip(job.completed_at)
            .is_some_and(|(deleted_at, completed_at)| {
                job.created_at <= deleted_at && deleted_at <= completed_at
            });
    Ok(current_generation.then_some((identity, job)))
}
