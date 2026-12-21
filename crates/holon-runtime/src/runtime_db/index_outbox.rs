//! Runtime index outbox repository implementation.

use anyhow::Result;
use chrono::{DateTime, Utc};

use crate::runtime_db::evidence::insert_runtime_index_changes_tx;
use crate::runtime_db::RuntimeDb;
use holon_storage::index_outbox::*;

/// Runtime index outbox repository.
pub struct RuntimeIndexOutboxRepository<'a> {
    pub(crate) db: &'a RuntimeDb,
}

pub use holon_storage::index_outbox::{
    RuntimeIndexChange, RuntimeIndexOperation, RuntimeIndexOutboxRow,
};

impl RuntimeIndexOutboxRepository<'_> {
    pub fn append_changes(&self, changes: &[RuntimeIndexChange]) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        self.db
            .transaction(|tx| insert_runtime_index_changes_tx(tx, changes))
    }

    /// Delete all runtime-index outbox rows for one agent in bounded batches
    /// while preserving its monotonic produced watermark.
    pub fn delete_all_for_agent(&self, agent_id: &str) -> Result<usize> {
        const OUTBOX_DELETE_BATCH_ROWS: usize = 500;

        let mut total_deleted = 0usize;
        loop {
            let deleted = self.db.transaction_with_context(
                crate::runtime_db::write_queue::RuntimeDbWriteContext::sync(
                    "runtime_db.index_outbox.delete_agent",
                    "runtime_index_outbox",
                )
                .with_agent_id(agent_id),
                |tx| delete_batch_for_agent_in(tx, agent_id, OUTBOX_DELETE_BATCH_ROWS),
            )?;
            total_deleted = total_deleted.saturating_add(deleted);
            if deleted < OUTBOX_DELETE_BATCH_ROWS {
                return Ok(total_deleted);
            }
        }
    }

    pub fn high_watermark(&self) -> Result<i64> {
        self.db
            .with_read(|connection| high_watermark_in(connection))
    }

    /// Return distinct agent ids that have at least one pending outbox row,
    /// ordered for deterministic processing.
    ///
    /// Can be served by the `idx_runtime_index_outbox_agent_seq` covering index,
    /// though the planner ultimately decides the access path.
    pub fn agent_ids_with_pending(&self) -> Result<Vec<String>> {
        self.db.with_read(agent_ids_with_pending_in)
    }

    pub(crate) async fn agent_ids_with_pending_async(&self) -> Result<Vec<String>> {
        self.db.with_read_async(agent_ids_with_pending_in).await
    }

    /// Distinct agent ids that ever produced an outbox change, including
    /// agents whose rows are fully consumed. Self-heal discovery uses this
    /// to find agents whose dirty marker or missing backfill checkpoints
    /// would otherwise have no consumer.
    pub fn agent_ids_with_watermarks(&self) -> Result<Vec<String>> {
        self.db.with_read(agent_ids_with_watermarks_in)
    }

    pub(crate) async fn agent_ids_with_watermarks_async(&self) -> Result<Vec<String>> {
        self.db.with_read_async(agent_ids_with_watermarks_in).await
    }

    pub fn high_watermark_for_agent(&self, agent_id: &str) -> Result<i64> {
        self.db
            .with_read(|connection| high_watermark_for_agent_in(connection, agent_id))
    }

    /// Monotonic produced watermark: the highest `change_seq` ever appended
    /// for the agent in this runtime database. Unlike
    /// [`Self::high_watermark_for_agent`], this does not fall back to 0 when
    /// consumed rows are deleted. Rows appended before the watermark table
    /// existed are still covered by taking the max with the current outbox.
    pub fn produced_watermark_for_agent(&self, agent_id: &str) -> Result<i64> {
        self.db
            .with_read(|connection| produced_watermark_for_agent_in(connection, agent_id))
    }

    /// Exact number of pending outbox rows for the agent. Sequence distance
    /// between cursors cannot substitute for this: `change_seq` is a global
    /// autoincrement shared across agents. Only rows above the agent's
    /// applied cursor count as pending; rows at or below it are already
    /// acknowledged and merely await GC.
    pub fn pending_count_for_agent(&self, agent_id: &str, after_change_seq: i64) -> Result<i64> {
        self.db.with_read(|connection| {
            let _query = crate::diagnostics::attribution::INDEX_PENDING_COUNT.start();
            pending_count_for_agent_in(connection, agent_id, after_change_seq)
        })
    }

    /// `created_at` of the oldest pending outbox row for the agent, the real
    /// propagation-delay anchor for index lag observability.
    pub fn oldest_pending_created_at_for_agent(
        &self,
        agent_id: &str,
        after_change_seq: i64,
    ) -> Result<Option<DateTime<Utc>>> {
        self.db.with_read(|connection| {
            let _query = crate::diagnostics::attribution::INDEX_PENDING_OLDEST.start();
            oldest_pending_created_at_for_agent_in(connection, agent_id, after_change_seq)
        })
    }

    pub fn read_after(
        &self,
        agent_id: &str,
        after_change_seq: i64,
        limit: usize,
    ) -> Result<Vec<RuntimeIndexOutboxRow>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .with_read(|connection| read_after_in(connection, agent_id, after_change_seq, limit))
    }

    pub fn delete_through(&self, agent_id: &str, through_change_seq: i64) -> Result<usize> {
        self.db
            .transaction(|tx| delete_through_in(tx, agent_id, through_change_seq))
    }

    /// Best-effort GC for acknowledged rows at or below `through_change_seq`.
    /// Returns the number of rows removed without opening a write transaction
    /// when no such row exists. Callers use it after the applied cursor has
    /// already covered those rows: either directly after consumption, after a
    /// full rebuild jumped the cursor, or to compensate a crash between apply
    /// and delete.
    pub fn delete_acknowledged_through(
        &self,
        agent_id: &str,
        through_change_seq: i64,
    ) -> Result<usize> {
        let has_acknowledged_rows = self.db.with_read(|connection| {
            has_acknowledged_rows(connection, agent_id, through_change_seq)
        })?;
        if !has_acknowledged_rows {
            return Ok(0);
        }
        self.delete_through(agent_id, through_change_seq)
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "index_outbox/writer_queue_tests.rs"]
mod writer_queue_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
