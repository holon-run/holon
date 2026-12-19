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
            let next = crate::runtime::workspace_recovery::build_agent_home_recovery_state(
                &stored,
                &command.data_dir,
                &crate::runtime::workspace_recovery::RecoveredProjection {
                    workspace_id: old.workspace_id.clone(),
                    execution_root_id: old.execution_root_id.clone(),
                    execution_root: old.execution_root.clone(),
                    occupancies,
                },
            )?;
            anyhow::ensure!(
                matches!(
                    std::fs::symlink_metadata(&old.execution_root),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound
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
mod tests {
    use super::*;
    use crate::runtime_db::RuntimeDb;
    use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
    use crate::types::{
        ActiveWorkspaceEntry, AgentStatus, Priority, ProjectionRecoveryPause, QueueEntryRecord,
        QueueEntryStatus, WorkspaceOccupancyRecord, WorktreeSession,
    };
    use std::path::{Path, PathBuf};

    fn fixture() -> Result<(tempfile::TempDir, RuntimeDb)> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            &dir.path().join("runtime.db"),
            &dir.path().join("runtime.db.lock"),
        )?;
        Ok((dir, db))
    }

    fn worktree_state(agent_id: &str, root: &Path) -> AgentState {
        let mut state = AgentState::new(agent_id);
        state.status = AgentStatus::AwakeIdle;
        state.active_workspace_entry = Some(ActiveWorkspaceEntry {
            workspace_id: "ws-1".into(),
            workspace_anchor: PathBuf::from("/tmp/holon-ws-anchor"),
            execution_root_id: format!("git_worktree_root:ws-1:{}", root.display()),
            execution_root: root.to_path_buf(),
            projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            cwd: root.to_path_buf(),
            occupancy_id: Some("occupancy-own".into()),
            projection_metadata: None,
        });
        state.worktree_session = Some(WorktreeSession {
            original_cwd: root.to_path_buf(),
            original_branch: "main".into(),
            worktree_path: root.to_path_buf(),
            worktree_branch: "issue-5080".into(),
        });
        state
    }

    fn occupancy(occupancy_id: &str, holder: &str, root_id: &str) -> WorkspaceOccupancyRecord {
        WorkspaceOccupancyRecord {
            occupancy_id: occupancy_id.into(),
            execution_root_id: root_id.into(),
            workspace_id: "ws-1".into(),
            holder_agent_id: holder.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        }
    }

    fn recovery_command(
        db: &RuntimeDb,
        data_dir: &Path,
        expected: AgentState,
    ) -> Result<ProjectionRecoveryCommand> {
        let old = expected.active_workspace_entry.as_ref().unwrap();
        let old_execution_root_id = old.execution_root_id.clone();
        db.execution_root_entries()
            .upsert(&crate::types::ExecutionRootEntry {
                execution_root_id: old.execution_root_id.clone(),
                workspace_id: old.workspace_id.clone(),
                filesystem_path: old.execution_root.clone(),
                root_kind: old.projection_kind,
                worktree: None,
                created_at: Utc::now(),
                removed_at: None,
            })?;
        let expected_occupancies =
            db.with_read(|conn| active_root_occupancies(conn, &old_execution_root_id))?;
        Ok(ProjectionRecoveryCommand {
            agent_id: expected.id.clone(),
            expected_incarnation: None,
            expected_agent_state: Box::new(expected),
            old_execution_root_id,
            expected_occupancies,
            data_dir: data_dir.to_path_buf(),
            audit_event: AuditEvent::legacy(
                "projection_recovered_to_agent_home",
                serde_json::json!({}),
            ),
        })
    }

    fn read_state(db: &RuntimeDb, agent_id: &str) -> AgentState {
        db.with_read(|connection| {
            let payload: String = connection.query_row(
                "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
                [agent_id],
                |row| row.get(0),
            )?;
            let mut state: AgentState = serde_json::from_str(&payload)?;
            state.pending = super::super::current_query::pending_queue_count(connection, agent_id)?;
            Ok(state)
        })
        .expect("agent state row")
    }

    fn released(db: &RuntimeDb, occupancy_id: &str) -> Option<String> {
        db.with_read(|connection| {
            Ok(connection
                .query_row(
                    "SELECT released_at FROM workspace_occupancies WHERE occupancy_id = ?1",
                    [occupancy_id],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .expect("occupancy read")
        .flatten()
    }

    #[test]
    fn commit_releases_own_occupancy_without_pausing() -> Result<()> {
        let (dir, db) = fixture()?;
        // The registered path never exists, so the commit's absence recheck holds.
        let root = dir.path().join("missing-root");
        let state = worktree_state("agent-a", &root);
        let root_id = &state
            .active_workspace_entry
            .as_ref()
            .unwrap()
            .execution_root_id;
        db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;

        db.workspace_occupancies()
            .upsert(&occupancy("occupancy-own", "agent-a", root_id))?;
        db.workspace_occupancies()
            .upsert(&occupancy("occupancy-foreign", "agent-b", root_id))?;
        db.workspace_occupancies()
            .upsert(&WorkspaceOccupancyRecord {
                released_at: Some(Utc::now()),
                ..occupancy("occupancy-released", "agent-a", root_id)
            })?;

        db.commit_projection_recovery(&recovery_command(&db, dir.path(), state.clone())?)?;
        let stored = read_state(&db, "agent-a");
        assert!(stored.projection_recovery_pause.is_none());
        assert_eq!(
            stored
                .projection_recovery_notice
                .as_ref()
                .unwrap()
                .old_execution_root,
            root
        );
        assert!(stored.worktree_session.is_none());
        assert!(released(&db, "occupancy-own").is_some());
        // Only this holder's matching active occupancy moved.
        assert!(released(&db, "occupancy-foreign").is_none());
        let already = released(&db, "occupancy-released").expect("prior release preserved");
        assert!(!already.is_empty());
        let events = db.audit_events().recent(Some("agent-a"), 10)?;
        assert!(events
            .iter()
            .any(|event| event.kind == "projection_recovered_to_agent_home"));
        Ok(())
    }

    #[test]
    fn existing_pause_confirmation_preserves_queued_project_work() -> Result<()> {
        let (dir, db) = fixture()?;
        let home = dir.path().join("home");
        std::fs::create_dir(&home)?;
        let mut state = worktree_state("agent-a", &dir.path().join("missing-root"));
        let now = Utc::now();
        let queued = QueueEntryRecord {
            message_id: "queued-project-message".into(),
            agent_id: state.id.clone(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&queued)?;
        state.pending = 1;
        let active = state.active_workspace_entry.as_ref().unwrap();
        let old_root = active.execution_root_id.clone();
        // A pre-upgrade pause is independent of the new fallback.
        state.active_workspace_entry = Some(
            crate::runtime::workspace_recovery::checked_agent_home(&home, &state.id)?,
        );
        state.worktree_session = None;
        state.projection_recovery_pause = Some(ProjectionRecoveryPause {
            old_workspace_id: "ws-1".into(),
            old_execution_root_id: old_root.clone(),
            reason: "workspace_projection_missing".into(),
            paused_at: now,
            agent_home_confirmed_at: None,
        });
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO agent_identities
                 (agent_id, kind, visibility, status, created_at, updated_at, payload_json)
                 VALUES ('agent-a', 'named', 'public', 'active',
                         '2026-12-10T00:00:00Z', '2026-12-10T00:00:00Z', '{}')",
                [],
            )?;
            upsert_agent_state_tx(tx, &state)?;
            Ok(())
        })?;
        let recovered = read_state(&db, "agent-a");
        assert_eq!(recovered.pending, 1);
        let pause = recovered.projection_recovery_pause.as_ref().unwrap();
        assert!(pause.agent_home_confirmed_at.is_none());
        assert!(db
            .confirm_projection_recovery(&recovered, 2, &home, "user:op")
            .is_err());
        assert_eq!(
            db.confirm_projection_recovery(&recovered, 1, &home, "user:op")?
                .0,
            "agent_home_confirmed"
        );
        let confirmed = read_state(&db, "agent-a");
        assert_eq!(confirmed.pending, 1);
        assert_eq!(db.queue_entries().latest(&queued.message_id)?, Some(queued));
        let retained = confirmed.projection_recovery_pause.as_ref().unwrap();
        assert_eq!(retained.old_execution_root_id, old_root);
        assert_eq!(retained.reason, pause.reason);
        assert!(retained.agent_home_confirmed_at.is_some());
        assert_eq!(
            confirmed.active_workspace_entry,
            recovered.active_workspace_entry
        );
        assert_eq!(
            db.confirm_projection_recovery(&confirmed, 1, &home, "user:op")?
                .0,
            "agent_home_already_confirmed"
        );
        let events = db.audit_events().recent(Some("agent-a"), 10)?;
        let confirmations: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "projection_recovery_agent_home_confirmed")
            .collect();
        assert_eq!(confirmations.len(), 1);
        assert_eq!(confirmations[0].data["operator"], "user:op");
        assert_eq!(confirmations[0].data["original_pause_reason"], pause.reason);
        assert_eq!(
            confirmations[0].data["released_occupancy_ids"],
            serde_json::json!([])
        );
        Ok(())
    }

    #[test]
    fn commit_rejects_stale_expected_state() -> Result<()> {
        let (dir, db) = fixture()?;
        let root = dir.path().join("missing-root");
        let state = worktree_state("agent-b", &root);
        db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
        let command = recovery_command(&db, dir.path(), state)?;
        db.commit_projection_recovery(&command)?;
        assert!(db.commit_projection_recovery(&command).is_err());
        let stored = read_state(&db, "agent-b");
        assert!(stored.projection_recovery_notice.is_some());
        Ok(())
    }

    #[test]
    fn commit_refuses_reappeared_root() -> Result<()> {
        let (dir, db) = fixture()?;
        // A present root directory blocks the recovery transaction.
        let root = dir.path().join("present-root");
        std::fs::create_dir_all(&root)?;
        let state = worktree_state("agent-c", &root);
        db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
        let result =
            db.commit_projection_recovery(&recovery_command(&db, dir.path(), state.clone())?);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("no longer confirmed absent"));
        assert_eq!(read_state(&db, "agent-c"), state);
        Ok(())
    }

    #[test]
    fn commit_rechecks_home_and_occupancy_after_preflight() -> Result<()> {
        let (dir, db) = fixture()?;
        let home = dir.path().join("home");
        let state = worktree_state("agent-a", &dir.path().join("gone"));
        db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
        let before = recovery_command(&db, &home, state.clone())?;
        assert!(db
            .commit_projection_recovery(&before)
            .unwrap_err()
            .to_string()
            .contains("AgentHome is not readable"));
        assert_eq!(read_state(&db, &state.id), state);

        std::fs::create_dir(&home)?;
        db.workspace_occupancies().upsert(&occupancy(
            "new-occupancy",
            &state.id,
            &before.old_execution_root_id,
        ))?;
        assert!(db
            .commit_projection_recovery(&before)
            .unwrap_err()
            .to_string()
            .contains("occupancy changed"));
        assert_eq!(read_state(&db, &state.id), state);
        assert!(released(&db, "new-occupancy").is_none());
        db.commit_projection_recovery(&recovery_command(&db, &home, state.clone())?)?;
        assert!(read_state(&db, &state.id)
            .projection_recovery_notice
            .is_some());
        Ok(())
    }

    #[test]
    fn commit_refuses_in_flight_business_without_touching_state_or_occupancy() -> Result<()> {
        let (dir, db) = fixture()?;
        let state = worktree_state("agent-busy", &dir.path().join("missing-root"));
        let root_id = &state
            .active_workspace_entry
            .as_ref()
            .unwrap()
            .execution_root_id;
        db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
        db.workspace_occupancies()
            .upsert(&occupancy("occupancy-own", &state.id, root_id))?;
        let now = Utc::now();
        let queue_entry = QueueEntryRecord {
            message_id: "claimed-message".into(),
            agent_id: state.id.clone(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&queue_entry)?;
        let error = db
            .commit_projection_recovery(&recovery_command(&db, dir.path(), state.clone())?)
            .expect_err("unresolved current claim blocks recovery");
        assert_eq!(error.to_string(), "in_flight_business");
        assert_eq!(read_state(&db, &state.id), state);
        assert!(released(&db, "occupancy-own").is_none());
        assert_eq!(
            db.queue_entries().latest(&queue_entry.message_id)?,
            Some(queue_entry)
        );
        Ok(())
    }
}
