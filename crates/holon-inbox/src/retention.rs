use crate::{stamp, InboxError, InboxStore, PruneResult, Result};
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::params;

impl InboxStore {
    /// Delete only the contiguous prefix of aged ACKed entries outside active
    /// claims and advance each owner's floor to its end. Expire retry
    /// tombstones independently.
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
        let max_source_dedup_entries = self.config.max_source_dedup_entries_per_stream;
        let tx = self.write()?;

        let floors = {
            let mut stmt = tx.prepare(
                "SELECT owner_agent_id, retained_floor_position FROM inbox_agent_state
                 WHERE retained_floor_position < head_position",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let cutoff = stamp(cutoff);
        let mut entries_deleted = 0;
        let mut floors_advanced = 0;
        {
            // Each recursive step checks exactly the next position: a blocked
            // entry ends the scan without touching the suffix.
            let mut prefix = tx.prepare(
                "WITH RECURSIVE prefix(position) AS (
                     SELECT ?2
                     UNION ALL
                     SELECT e.position FROM prefix p
                     JOIN inbox_entries e
                       ON e.owner_agent_id = ?1 AND e.position = p.position + 1
                     WHERE e.acked_at <= ?3 AND NOT EXISTS (
                         SELECT 1 FROM inbox_wait_claims w
                         WHERE w.owner_agent_id = e.owner_agent_id
                           AND w.binding_id = e.binding_id
                           AND w.binding_generation = e.binding_generation
                           AND w.matched_entry_id = e.entry_id
                           AND w.admission_status IN ('armed', 'matched_pending')
                     )
                 )
                 SELECT MAX(position) FROM prefix",
            )?;
            for (owner, floor) in floors {
                let new_floor: i64 =
                    prefix.query_row(params![owner, floor, cutoff], |row| row.get(0))?;
                if new_floor == floor {
                    continue;
                }
                entries_deleted += tx.execute(
                    "DELETE FROM inbox_entries
                     WHERE owner_agent_id = ?1 AND position > ?2 AND position <= ?3",
                    params![owner, floor, new_floor],
                )?;
                floors_advanced += tx.execute(
                    "UPDATE inbox_agent_state
                     SET retained_floor_position = ?2, updated_at = ?3
                     WHERE owner_agent_id = ?1",
                    params![owner, new_floor, now],
                )?;
            }
        }
        let tombstones_deleted = tx.execute(
            "DELETE FROM inbox_dedup_tombstones WHERE expires_at <= ?1",
            [&now],
        )?;
        let source_dedup_deleted =
            crate::source_streams::prune_source_dedup_tx(&tx, max_source_dedup_entries, &now)?;
        tx.commit()?;
        Ok(PruneResult {
            entries_deleted,
            tombstones_deleted,
            floors_advanced,
            source_dedup_deleted,
        })
    }

    /// Remove all rows owned by an agent. Entry deletion cascades to payloads.
    pub fn purge_agent(&mut self, owner: &str) -> Result<()> {
        let tx = self.write()?;
        crate::source_streams::invalidate_owner_pending_tx(&tx, owner, None)?;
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
