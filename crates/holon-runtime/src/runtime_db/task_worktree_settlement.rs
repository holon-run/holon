//! Durable admission fence and cleanup decision for one-shot task worktrees.
//! An existing intent is not proof of process exit or Git removal.

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use holon_storage::agent_registry::agent_identity_on;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use uuid::Uuid;

use crate::types::{
    ActiveWorkspaceEntry, AgentRegistryStatus, WorkspaceOccupancyRecord, WorktreeSession,
};

use super::{
    evidence::{upsert_agent_state_at_tx, upsert_workspace_occupancy_tx},
    repositories::{decode_workspace_occupancy_payload, projected_agent_state_on},
    RuntimeDb,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskWorktreeSettlementBinding {
    pub(crate) parent_id: String,
    pub(crate) parent_incarnation: u64,
    pub(crate) task_id: String,
    pub(crate) child_id: String,
    pub(crate) child_incarnation: u64,
    pub(crate) execution_root_id: String,
    pub(crate) nonce: Uuid,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TaskWorktreeSettlement {
    pub(crate) binding: TaskWorktreeSettlementBinding,
    pub(crate) outcome: Option<Value>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskWorktreeIntentWrite {
    Inserted,
    ExistingIntent,
    ExistingOutcome(Value),
}

pub(crate) struct TaskWorktreeSettlementRepository<'a> {
    db: &'a RuntimeDb,
}

impl RuntimeDb {
    pub(crate) fn task_worktree_settlements(&self) -> TaskWorktreeSettlementRepository<'_> {
        TaskWorktreeSettlementRepository { db: self }
    }
}

impl TaskWorktreeSettlementRepository<'_> {
    /// Only `Inserted` starts a new cleanup attempt. In particular, recovery
    /// from `ExistingIntent` must not repeat Git effects.
    pub(crate) fn write_intent(
        &self,
        binding: &TaskWorktreeSettlementBinding,
    ) -> Result<TaskWorktreeIntentWrite> {
        binding.validate()?;
        self.db.transaction(|tx| {
            if let Some(record) = find_by_parent_task_on(
                tx,
                &binding.parent_id,
                binding.parent_incarnation,
                &binding.task_id,
            )? {
                ensure!(
                    record.binding == *binding,
                    "task worktree settlement binding conflict"
                );
                return Ok(match record.outcome {
                    Some(outcome) => TaskWorktreeIntentWrite::ExistingOutcome(outcome),
                    None => TaskWorktreeIntentWrite::ExistingIntent,
                });
            }

            tx.execute(
                "INSERT INTO task_worktree_settlements (
                    parent_id, parent_incarnation, task_id, child_id, child_incarnation,
                    execution_root_id, nonce
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    binding.parent_id,
                    binding.parent_incarnation,
                    binding.task_id,
                    binding.child_id,
                    binding.child_incarnation,
                    binding.execution_root_id,
                    binding.nonce.to_string(),
                ],
            )
            .context("inserting task worktree settlement intent")?;
            Ok(TaskWorktreeIntentWrite::Inserted)
        })
    }

    pub(crate) fn find_by_parent_task(
        &self,
        parent_id: &str,
        parent_incarnation: u64,
        task_id: &str,
    ) -> Result<Option<TaskWorktreeSettlement>> {
        self.db
            .with_read(|conn| find_by_parent_task_on(conn, parent_id, parent_incarnation, task_id))
    }

    /// A cleanup outcome does not release the fenced child incarnation.
    pub(crate) fn has_for_child(&self, child_id: &str, child_incarnation: u64) -> Result<bool> {
        self.db
            .with_read(|conn| has_for_child_on(conn, child_id, child_incarnation))
    }

    pub(crate) async fn has_for_child_async(
        &self,
        child_id: &str,
        child_incarnation: u64,
    ) -> Result<bool> {
        let child_id = child_id.to_owned();
        self.db
            .with_read_async_labeled("task_worktree_admission", move |conn| {
                has_for_child_on(conn, &child_id, child_incarnation)
            })
            .await
    }

    pub(crate) async fn has_for_activating_child(
        &self,
        child_id: &str,
        child_incarnation: u64,
    ) -> Result<bool> {
        let child_id = child_id.to_owned();
        self.db
            .with_preparation_read_async_labeled("task_worktree_activation", move |conn| {
                has_for_child_on(conn, &child_id, child_incarnation)
            })
            .await
    }

    /// Retire the drained child's exact projection and/or matching legacy
    /// session before removing the checkout, without relying on legacy
    /// `workspace_occupancies` to prove ownership or absence of competing users.
    ///
    /// Runs `verify_real_references` inside the same SQLite write transaction
    /// before committing the detach so any competing reference or failed check
    /// rolls back atomically with zero partial transfer.
    /// The caller holds the real-checkout cleanup lease across this call.
    pub(crate) fn detach_child_projection(
        &self,
        binding: &TaskWorktreeSettlementBinding,
        expected_projection: Option<&ActiveWorkspaceEntry>,
        legacy_session: Option<&WorktreeSession>,
        mut verify_real_references: impl FnMut(&rusqlite::Transaction<'_>) -> Result<()>,
    ) -> Result<()> {
        binding.validate()?;
        if let Some(projection) = expected_projection {
            ensure!(
                projection.execution_root_id == binding.execution_root_id,
                "task worktree handoff projection does not match the binding"
            );
        }
        self.db.transaction(|tx| {
            let settlement = find_by_parent_task_on(
                tx,
                &binding.parent_id,
                binding.parent_incarnation,
                &binding.task_id,
            )?
            .context("task worktree handoff has no settlement intent")?;
            ensure!(
                settlement.binding == *binding && settlement.outcome.is_none(),
                "task worktree handoff requires the exact in-progress intent"
            );
            let identity = agent_identity_on(tx, &binding.child_id)?
                .context("task worktree handoff child identity is missing")?;
            ensure!(
                identity.agent_id == binding.child_id
                    && identity.incarnation == binding.child_incarnation
                    && identity.status == AgentRegistryStatus::Active
                    && identity.parent_agent_id.as_deref() == Some(binding.parent_id.as_str())
                    && identity.delegated_from_task_id.as_deref() == Some(binding.task_id.as_str()),
                "task worktree handoff child identity or incarnation is not active for this task"
            );
            let mut state = projected_agent_state_on(tx, &binding.child_id)?
                .context("task worktree handoff child state is missing")?;
            match expected_projection {
                Some(projection) => {
                    ensure!(
                        state.id == binding.child_id
                            && state.active_workspace_entry.as_ref() == Some(projection),
                        "task worktree handoff child projection changed"
                    );
                    ensure!(
                        crate::runtime::workspace::effective_access_for_active_entry(
                            &state.id,
                            &state.attached_workspaces,
                            Some(projection),
                            None,
                        ) == crate::system::WorkspaceEffectiveAccess::ReadWrite,
                        "task worktree handoff child write access was revoked"
                    );
                }
                None => {
                    ensure!(
                        state.id == binding.child_id
                            && state
                                .active_workspace_entry
                                .as_ref()
                                .is_none_or(
                                    |entry| entry.execution_root_id != binding.execution_root_id
                                ),
                        "task worktree handoff child projection changed"
                    );
                }
            }
            if let Some(session) = legacy_session {
                ensure!(
                    state.worktree_session.as_ref() == Some(session),
                    "task worktree handoff child session changed"
                );
                state.worktree_session = None;
            }

            verify_real_references(tx)?;

            let now = Utc::now();
            if let Some(projection) = expected_projection {
                state.active_workspace_entry = None;
                // Best-effort housekeeping for any matching legacy occupancy
                // record while occupancy writes remain enabled until #5844;
                // missing or unrelated legacy rows never gate the handoff.
                if let Some(occupancy_id) = projection.occupancy_id.as_deref() {
                    release_matching_legacy_occupancy_on(
                        tx,
                        occupancy_id,
                        &binding.child_id,
                        &binding.execution_root_id,
                        now,
                    )?;
                }
            }
            if expected_projection.is_some() || legacy_session.is_some() {
                upsert_agent_state_at_tx(tx, &state, now)?;
            }
            Ok(())
        })
    }

    /// Persist the exact terminal payload before the parent acknowledges it.
    /// A retry may verify the same decision but may never replace it.
    pub(crate) fn write_outcome(
        &self,
        binding: &TaskWorktreeSettlementBinding,
        outcome: &Value,
    ) -> Result<()> {
        binding.validate()?;
        ensure!(
            outcome.is_object(),
            "task worktree settlement outcome must be an object"
        );
        let payload = serde_json::to_string(outcome)?;
        self.db.transaction(|tx| {
            let record = find_by_parent_task_on(
                tx,
                &binding.parent_id,
                binding.parent_incarnation,
                &binding.task_id,
            )?
            .context("task worktree settlement outcome has no intent")?;
            ensure!(
                record.binding == *binding,
                "task worktree settlement binding conflict"
            );
            if let Some(stored_outcome) = record.outcome {
                ensure!(
                    stored_outcome == *outcome,
                    "task worktree settlement outcome conflict"
                );
                return Ok(());
            }

            let changed = tx.execute(
                "UPDATE task_worktree_settlements SET outcome_json = ?4
                 WHERE parent_id = ?1 AND parent_incarnation = ?2 AND task_id = ?3
                   AND outcome_json IS NULL",
                params![
                    binding.parent_id,
                    binding.parent_incarnation,
                    binding.task_id,
                    payload
                ],
            )?;
            ensure!(
                changed == 1,
                "task worktree settlement outcome was not recorded"
            );
            Ok(())
        })
    }
}

pub(super) fn release_matching_legacy_occupancy_on(
    tx: &rusqlite::Transaction<'_>,
    occupancy_id: &str,
    holder_agent_id: &str,
    execution_root_id: &str,
    now: chrono::DateTime<Utc>,
) -> Result<()> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM workspace_occupancies
             WHERE occupancy_id = ?1 AND released_at IS NULL",
            [occupancy_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(());
    };
    let mut record = decode_workspace_occupancy_payload(&payload)?;
    if record.holder_agent_id == holder_agent_id
        && record.execution_root_id == execution_root_id
        && record.released_at.is_none()
    {
        record.released_at = Some(now);
        upsert_workspace_occupancy_tx(tx, &record)?;
    }
    Ok(())
}

#[allow(dead_code)]
pub(super) fn ensure_unique_active_occupancy_on(
    conn: &Connection,
    expected: &WorkspaceOccupancyRecord,
) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT occupancy_id, payload_json FROM workspace_occupancies
         WHERE execution_root_id = ?1 AND released_at IS NULL LIMIT 2",
    )?;
    let mut rows = statement.query([&expected.execution_root_id])?;
    let first = rows
        .next()?
        .context("task worktree handoff active occupancy is missing")?;
    ensure!(
        first.get_ref(0)?.as_str()? == expected.occupancy_id
            && decode_workspace_occupancy_payload(first.get_ref(1)?.as_str()?)? == *expected
            && rows.next()?.is_none(),
        "task worktree handoff requires the exact sole active occupancy"
    );
    Ok(())
}

impl TaskWorktreeSettlementBinding {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.parent_id.trim().is_empty()
                && self.parent_incarnation > 0
                && !self.task_id.trim().is_empty()
                && !self.child_id.trim().is_empty()
                && self.child_incarnation > 0
                && !self.execution_root_id.trim().is_empty()
                && !self.nonce.is_nil(),
            "incomplete task worktree settlement binding"
        );
        Ok(())
    }
}

fn has_for_child_on(conn: &Connection, child_id: &str, child_incarnation: u64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_worktree_settlements
                       WHERE child_id = ?1 AND child_incarnation = ?2)",
        params![child_id, child_incarnation],
        |row| row.get(0),
    )?)
}

fn find_by_parent_task_on(
    conn: &Connection,
    parent_id: &str,
    parent_incarnation: u64,
    task_id: &str,
) -> Result<Option<TaskWorktreeSettlement>> {
    let row = conn
        .query_row(
            "SELECT child_id, child_incarnation, execution_root_id, nonce, outcome_json
             FROM task_worktree_settlements
             WHERE parent_id = ?1 AND parent_incarnation = ?2 AND task_id = ?3",
            params![parent_id, parent_incarnation, task_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(child_id, child_incarnation, execution_root_id, nonce, outcome_json)| {
            Ok(TaskWorktreeSettlement {
                binding: TaskWorktreeSettlementBinding {
                    parent_id: parent_id.to_owned(),
                    parent_incarnation,
                    task_id: task_id.to_owned(),
                    child_id,
                    child_incarnation,
                    execution_root_id,
                    nonce: Uuid::parse_str(&nonce)
                        .context("invalid task worktree settlement nonce")?,
                },
                outcome: outcome_json
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .context("invalid task worktree settlement outcome")?,
            })
        },
    )
    .transpose()
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;
