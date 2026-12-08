//! Read-only transfer to the exact durable Stop; local cancellation is not itself an ACK.
use super::OriginalChildTaskAddress;
use crate::runtime::OriginalChildTaskProducer;
use crate::runtime_db::task_stop::{self, TaskStopSignal};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension, Transaction};

pub(crate) struct OriginalChildMonitorStopHandoff {
    original: OriginalChildTaskAddress,
    _effect_seq: u64,
}
impl OriginalChildMonitorStopHandoff {
    pub(crate) fn matches_original(&self, source: &OriginalChildTaskProducer) -> bool {
        &self.original == source.address()
    }
}
pub(crate) fn observe_original_child_monitor_stop_handoff_tx(
    tx: &Transaction<'_>,
    source: &OriginalChildTaskProducer,
) -> Result<Option<OriginalChildMonitorStopHandoff>> {
    source.validate_original_monitor_cancellation()?;
    let scope = &source.address().scope;
    let selected: Option<u64> = tx
        .query_row(
            "SELECT MAX(effect_seq) FROM task_stop_effects
             WHERE agent_id=?1 AND identity_incarnation=?2 AND task_id=?3
               AND json_extract(intent_json,'$.lease_id')=?4
               AND json_extract(intent_json,'$.owner_epoch')=?5",
            params![
                scope.agent_id,
                scope.identity_incarnation,
                source.address().admitted.key.id,
                source.address().lease_id,
                source.address().owner_epoch
            ],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(seq) = selected else {
        return Ok(None);
    };
    let records = task_stop::observe_task_stops_tx(tx, scope, Some(seq), false, None)?;
    let record = records
        .records
        .first()
        .context("original child Stop effect vanished")?;
    let view = source.source_view()?;
    // The sealed actual ACK preserves the binding present when Stop froze.
    // The pre-spawn admitted Task is only the original generation source.
    record.intent.validate_original(&record.ack_task)?;
    ensure!(
        record.intent.task.scope == *scope
            && record.intent.task.key == source.address().admitted.key
            && record.intent.owner_epoch == source.address().owner_epoch
            && record.intent.lease_id.as_deref() == Some(source.address().lease_id.as_str())
            && record.intent.signal == TaskStopSignal::Abort
            && record.ack_task.status == crate::types::TaskStatus::Cancelled,
        "original child monitor Stop handoff differs from its exact lease/generation"
    );
    view.validate_generation(&record.ack_task)?;
    drop(view);
    if !source.original_stop_covers_actual_monitor_facets(
        &record.intent,
        &record.ack_task,
        &record.progress,
    )? {
        // A legitimate older Stop may know less than the actual spawned stage.
        // Keep the sole source responsibility until a complete durable handoff.
        return Ok(None);
    }
    Ok(Some(OriginalChildMonitorStopHandoff {
        original: source.address().clone(),
        _effect_seq: seq,
    }))
}
