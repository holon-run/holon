//! Contract 5080/4 DB projection core: one transaction that swings an agent
//! back to AgentHome after its registered worktree projection is confirmed
//! absent, releases only that holder's matching occupancy, and records the
//! durable context notice with an audit trail.
//!
//! Re-entry is safe: the expected-state guard rejects a stale or repeated
//! commit, the root-absence recheck refuses to recover under a reappearing
//! path, and the new active root no longer qualifies for fallback.

mod business;

pub(crate) use business::persisted_business_blocker;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::OptionalExtension;

use super::evidence::{append_audit_event_ack_tx, upsert_agent_state_tx};
use super::transitions::{AgentStateMutation, TransitionCommit};
use crate::runtime_db::repositories::{decode_workspace_occupancy_payload, timestamp};
use crate::types::{AgentState, AuditEvent};

pub(crate) struct ProjectionRecoveryCommand {
    pub agent_id: String,
    /// Current identity incarnation; `None` skips the identity check.
    pub expected_incarnation: Option<u64>,
    /// The state the recovery decision was made against. A concurrent
    /// mutation fails the commit instead of recovering underneath it.
    pub expected_agent_state: Box<AgentState>,
    pub old_execution_root_id: String,
    pub expected_occupancies: Vec<(String, String)>,
    pub data_dir: std::path::PathBuf,
    pub unavailable_reason: Option<String>,
    pub audit_event: AuditEvent,
}

impl super::RuntimeDb {
    pub(crate) fn confirm_projection_recovery(
        &self,
        expected: &AgentState,
        incarnation: u64,
        data_dir: &std::path::Path,
        operator: &str,
    ) -> Result<(&'static str, TransitionCommit)> {
        self.transaction(|tx| {
            let agent_id = expected.id.as_str();
            let identity = holon_storage::conversation::active_agent_identity(tx, agent_id)?
                .context("agent identity no longer active")?;
            anyhow::ensure!(
                identity.agent_incarnation == incarnation,
                "agent identity changed before AgentHome confirmation"
            );
            let stored: String = tx.query_row(
                "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
                [agent_id],
                |row| row.get(0),
            )?;
            let mut stored: AgentState = serde_json::from_str(&stored)?;
            stored.pending = super::current_query::pending_queue_count(tx, agent_id)?;
            anyhow::ensure!(
                &stored == expected,
                "agent state changed before AgentHome confirmation; retry"
            );
            let Some(pause) = stored.projection_recovery_pause.as_ref() else {
                return Ok((
                    "projection_recovery_not_paused",
                    TransitionCommit::default(),
                ));
            };
            if pause.agent_home_confirmed_at.is_some() {
                return Ok(("agent_home_already_confirmed", TransitionCommit::default()));
            }
            let active = stored
                .active_workspace_entry
                .as_ref()
                .context("cannot confirm AgentHome without an active projection")?;
            let home = crate::runtime::workspace::canonical_agent_home_active_entry(
                data_dir,
                agent_id,
                active.access_mode,
            )?;
            anyhow::ensure!(
                active == &home && stored.worktree_session.is_none(),
                "active projection is not the expected AgentHome"
            );
            std::fs::read_dir(&home.execution_root).context("AgentHome is not readable")?;
            check_idle(tx, &stored)?;
            // Automatic recovery released the holder's old rows. A new
            // occupancy for this ID might belong to a replacement generation.
            let holds_old_root: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspace_occupancies
                 WHERE holder_agent_id = ?1 AND execution_root_id = ?2 AND released_at IS NULL)",
                rusqlite::params![agent_id, pause.old_execution_root_id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                !holds_old_root,
                "holder still has occupancy on the old root"
            );

            let confirmed_at = Utc::now();
            let mut next = stored.clone();
            next.projection_recovery_pause
                .as_mut()
                .expect("pause was matched above")
                .agent_home_confirmed_at = Some(confirmed_at);
            let event = AuditEvent::legacy(
                "projection_recovery_agent_home_confirmed",
                serde_json::json!({
                    "agent_id": agent_id,
                    "operator": operator,
                    "confirmed_at": confirmed_at,
                    "target_workspace_id": home.workspace_id,
                    "target_execution_root_id": home.execution_root_id,
                    "old_execution_root_id": pause.old_execution_root_id,
                    "original_pause_reason": pause.reason,
                    "released_occupancy_ids": [],
                }),
            );
            upsert_agent_state_tx(tx, &next)?;
            let (audit, _) = append_audit_event_ack_tx(tx, Some(agent_id), &event)?;
            let mut commit = TransitionCommit {
                applied: true,
                ..Default::default()
            };
            commit.effects.agent_state = Some(AgentStateMutation {
                expected: Some(Box::new(stored)),
                record: Box::new(next),
            });
            commit.effects.audit_events.push(audit);
            Ok(("agent_home_confirmed", commit))
        })
    }

    pub(crate) fn commit_projection_recovery(
        &self,
        command: &ProjectionRecoveryCommand,
    ) -> Result<TransitionCommit> {
        self.transaction(|tx| {
            let agent_id = command.agent_id.as_str();
            anyhow::ensure!(
                command.expected_agent_state.id == command.agent_id,
                "projection recovery command identity mismatch"
            );
            if let Some(expected) = command.expected_incarnation {
                let stored: Option<String> = tx
                    .query_row(
                        "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                        [agent_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let incarnation = stored
                    .map(|payload| {
                        serde_json::from_str::<crate::types::AgentIdentityRecord>(&payload)
                    })
                    .transpose()?
                    .map(|identity| identity.incarnation);
                if incarnation != Some(expected) {
                    bail!("projection recovery identity incarnation is no longer current");
                }
            }
            let stored: Option<String> = tx
                .query_row(
                    "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get(0),
                )
                .optional()?;
            let stored: String =
                stored.context("agent state row vanished before projection recovery")?;
            let mut stored: AgentState = serde_json::from_str(&stored)?;
            stored.pending = super::current_query::pending_queue_count(tx, agent_id)?;
            if stored != *command.expected_agent_state {
                bail!("agent state changed during projection recovery; retry next poll");
            }
            check_idle(tx, &stored)?;
            anyhow::ensure!(
                stored.projection_recovery_pause.is_none(),
                "existing recovery pause blocks automatic fallback"
            );
            // Re-verify the recovered root is still absent under the write
            // transaction before any state moves.
            let old = stored
                .active_workspace_entry
                .as_ref()
                .context("active projection disappeared before recovery commit")?;
            anyhow::ensure!(
                old.execution_root_id == command.old_execution_root_id
                    && old.projection_kind
                        == crate::system::WorkspaceProjectionKind::GitWorktreeRoot,
                "recovery target does not match the active worktree"
            );
            let root = super::ExecutionRootEntryRepository::get_on(tx, &old.execution_root_id)?
                .context("active worktree registration vanished before recovery commit")?;
            anyhow::ensure!(
                root.workspace_id == old.workspace_id
                    && root.root_kind == old.projection_kind
                    && root.filesystem_path == old.execution_root,
                "active worktree registration changed before recovery commit"
            );
            let occupancies = active_root_occupancies(tx, &old.execution_root_id)?;
            anyhow::ensure!(
                occupancies == command.expected_occupancies,
                "worktree occupancy changed before projection recovery commit"
            );
            let last_known_branch = crate::runtime::workspace_recovery::last_known_branch_for(
                &stored,
                old,
                Some(&root),
            );
            let last_known_head_commit =
                crate::runtime::workspace_recovery::last_known_head_commit_for(Some(&root));
            let next = crate::runtime::workspace_recovery::build_agent_home_recovery_state(
                &stored,
                &command.data_dir,
                &crate::runtime::workspace_recovery::RecoveredProjection {
                    workspace_id: old.workspace_id.clone(),
                    execution_root_id: old.execution_root_id.clone(),
                    execution_root: old.execution_root.clone(),
                    occupancies,
                    last_known_repo: Some(old.workspace_anchor.clone()),
                    last_known_branch,
                    last_known_head_commit,
                    unavailable_reason: command
                        .unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "directory_missing".into()),
                },
            )?;
            anyhow::ensure!(
                matches!(
                    crate::runtime::worktree_evidence::ordinary_directory_classified(
                        &old.execution_root
                    ),
                    Ok(None)
                ),
                "registered root is no longer confirmed absent before projection recovery commit"
            );
            upsert_agent_state_tx(tx, &next)?;
            let released =
                release_holder_occupancy_tx(tx, agent_id, &command.old_execution_root_id)?;
            let mut event = command.audit_event.clone();
            event.data["released_occupancy_ids"] = serde_json::json!(released);
            let (audit, _) = append_audit_event_ack_tx(tx, Some(agent_id), &event)?;
            let mut commit = TransitionCommit {
                applied: true,
                ..Default::default()
            };
            commit.effects.agent_state = Some(AgentStateMutation {
                expected: Some(command.expected_agent_state.clone()),
                record: Box::new(next),
            });
            commit.effects.audit_events.push(audit);
            Ok(commit)
        })
    }
}

fn check_idle(connection: &rusqlite::Connection, state: &AgentState) -> Result<()> {
    anyhow::ensure!(
        !crate::runtime::workspace_recovery::has_execution_in_flight(state),
        "in_flight_business"
    );
    if let Some(reason) = persisted_business_blocker(connection, &state.id)? {
        bail!("{reason}");
    }
    Ok(())
}

pub(crate) fn active_root_occupancies(
    connection: &rusqlite::Connection,
    execution_root_id: &str,
) -> Result<Vec<(String, String)>> {
    let mut statement = connection.prepare(
        "SELECT occupancy_id, payload_json FROM workspace_occupancies
         WHERE execution_root_id = ?1 AND released_at IS NULL ORDER BY occupancy_id",
    )?;
    let records = statement.query_map([execution_root_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(records.collect::<rusqlite::Result<_>>()?)
}

/// Release every active occupancy row this holder still holds on the
/// recovered root. Other holders' rows and already-released rows are
/// untouched; row-level identity conditions make the write idempotent.
fn release_holder_occupancy_tx(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
    execution_root_id: &str,
) -> Result<Vec<String>> {
    let now = Utc::now();
    let rows: Vec<(String, String)> = {
        let mut select = tx.prepare(
            "SELECT occupancy_id, payload_json FROM workspace_occupancies
             WHERE holder_agent_id = ?1 AND execution_root_id = ?2
               AND released_at IS NULL",
        )?;
        let matches = select.query_map([agent_id, execution_root_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        matches.collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut released = Vec::new();
    for (occupancy_id, payload) in rows {
        let mut record = decode_workspace_occupancy_payload(&payload)
            .with_context(|| format!("decoding occupancy {occupancy_id}"))?;
        anyhow::ensure!(
            record.occupancy_id == occupancy_id
                && record.holder_agent_id == agent_id
                && record.execution_root_id == execution_root_id,
            "occupancy row identity mismatch for {occupancy_id}"
        );
        record.released_at = Some(now);
        let updated = serde_json::to_string(&record)?;
        let changed = tx.execute(
            "UPDATE workspace_occupancies
             SET released_at = ?1, payload_json = ?2
             WHERE occupancy_id = ?3 AND holder_agent_id = ?4 AND released_at IS NULL",
            rusqlite::params![timestamp(now), updated, occupancy_id, agent_id],
        )?;
        if changed == 1 {
            released.push(occupancy_id);
        }
    }
    Ok(released)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
