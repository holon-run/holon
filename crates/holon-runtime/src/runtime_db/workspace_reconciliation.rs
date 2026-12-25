use std::path::Path;

use anyhow::{ensure, Context, Result};
use holon_domain::{ExecutionRootEntry, WorkspaceEntry};
use rusqlite::{params, Connection, OptionalExtension};

use crate::runtime::workspace::{
    normalize_or_raw, path_matches_checkout, query_workspace_usage_on,
    WorkspaceExecutionObservation, WorkspaceUsageQuery, WorkspaceUsageReason,
};

use super::{
    agent_deletion_cleanup::conflict_resolution::{
        detach_deleting_projection_for_reconciliation_tx, verify_deleting_projection_detachable_on,
        ProvenDeletingProjection,
    },
    RuntimeDb,
};

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;

pub(crate) enum ReconciliationReferences {
    Blocked(String),
    Ambiguous(String),
    PendingOperation(String),
    Quiet {
        deleting_projections: Vec<ProvenDeletingProjection>,
    },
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

    /// Validate absence of live references in the same writer transaction as
    /// any proven deleting-projection detachment. Never reads or mutates legacy
    /// `workspace_occupancies` (#5845). Must be called under the root cleanup
    /// lease after double-absence proof.
    #[cfg(test)]
    pub(crate) fn apply_reconciliation_references(
        &self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
        batch_id: &str,
    ) -> Result<ReconciliationReferences> {
        self.apply_reconciliation_references_with_live_executions(
            workspace,
            root,
            batch_id,
            &[],
            |_| false,
        )
    }

    pub(crate) fn apply_reconciliation_references_with_live_executions(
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
                deleting_projections,
            } = &references
            else {
                return Ok(references);
            };
            for projection in deleting_projections {
                detach_deleting_projection_for_reconciliation_tx(tx, root, projection, batch_id)?;
            }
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

    Ok(ReconciliationReferences::Quiet {
        deleting_projections,
    })
}
