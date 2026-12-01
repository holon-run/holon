use crate::{stamp, InboxError, InboxStore, PruneResult, Result};
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::params;

impl InboxStore {
    /// Remove aged ACKed entries outside active claims, expire retry
    /// tombstones independently, and move only the contiguous retained floor.
    pub fn prune_retained(
        &mut self,
        now: DateTime<Utc>,
        acked_retention: TimeDelta,
    ) -> Result<PruneResult> {
        if acked_retention < TimeDelta::zero() {
            return Err(InboxError::Invalid("negative inbox ACK retention"));
        }
        let cutoff = now
            .checked_sub_signed(acked_retention)
            .ok_or(InboxError::Invalid("timestamp out of range"))?;
        let now = stamp(now);
        let tx = self.write()?;

        let entries_deleted = tx.execute(
            "DELETE FROM inbox_entries
             WHERE acked_at <= ?1 AND NOT EXISTS (
                 SELECT 1 FROM inbox_wait_claims w
                 WHERE w.owner_agent_id = inbox_entries.owner_agent_id
                   AND w.binding_id = inbox_entries.binding_id
                   AND w.binding_generation = inbox_entries.binding_generation
                   AND w.matched_entry_id = inbox_entries.entry_id
                   AND w.admission_status IN ('armed', 'matched_pending')
             )",
            [stamp(cutoff)],
        )?;
        let floors_advanced = tx.execute(
            "UPDATE inbox_agent_state
             SET retained_floor_position = COALESCE(
                     (SELECT e.position - 1 FROM inbox_entries e
                      WHERE e.owner_agent_id = inbox_agent_state.owner_agent_id
                        AND e.position > inbox_agent_state.retained_floor_position
                      ORDER BY e.position LIMIT 1),
                     head_position
                 ),
                 updated_at = ?1
             WHERE retained_floor_position < head_position AND NOT EXISTS (
                 SELECT 1 FROM inbox_entries e
                 WHERE e.owner_agent_id = inbox_agent_state.owner_agent_id
                   AND e.position = inbox_agent_state.retained_floor_position + 1
             )",
            [&now],
        )?;
        let tombstones_deleted = tx.execute(
            "DELETE FROM inbox_dedup_tombstones WHERE expires_at <= ?1",
            [&now],
        )?;
        tx.commit()?;
        Ok(PruneResult {
            entries_deleted,
            tombstones_deleted,
            floors_advanced,
        })
    }

    /// Remove all rows owned by an agent. Entry deletion cascades to payloads.
    pub fn purge_agent(&mut self, owner: &str) -> Result<()> {
        let tx = self.write()?;
        tx.execute(
            "DELETE FROM inbox_wait_claims WHERE owner_agent_id = ?1",
            params![owner],
        )?;
        tx.execute(
            "DELETE FROM inbox_dedup_tombstones WHERE owner_agent_id = ?1",
            params![owner],
        )?;
        tx.execute(
            "DELETE FROM inbox_entries WHERE owner_agent_id = ?1",
            params![owner],
        )?;
        tx.execute(
            "DELETE FROM inbox_bindings WHERE owner_agent_id = ?1",
            params![owner],
        )?;
        tx.execute(
            "DELETE FROM inbox_agent_state WHERE owner_agent_id = ?1",
            params![owner],
        )?;
        tx.commit()?;
        Ok(())
    }
}
