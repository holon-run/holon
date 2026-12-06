//! Task output order and source identity come from generation-owned Messages.
use super::*;
use crate::{
    runtime::resident_input_evidence::{EvidenceLocator, QualifiedInputEvidence},
    types::{MessageOrigin, TaskStatus},
};

// Keep source extraction in SQLite: unrelated Message bodies must never be
// copied or deserialized. Match the typed origin and metadata string tests.
pub(super) const MESSAGE_HAS_TASK_SOURCE: &str = "CASE WHEN json_valid(m.payload_json) THEN
    json_extract(m.payload_json,'$.origin.kind')='task'
    AND json_type(m.payload_json,'$.metadata.task_id')='text' END";
// A generic Message tombstone is permanent. A companion-only entry is a
// fixed-generation negative, superseded by any same-generation canonical row.
// Its migrated prune_revision is a placeholder, not a version fence.
const MESSAGE_HEADERS: &str = "WITH prunes AS NOT MATERIALIZED (
    SELECT p.record_id,p.prune_revision,p.message_id,p.message_seq,p.created_at,
           p.task_id,p.is_result,p.message_status
    FROM task_output_message_prune_tombstones p
    WHERE p.agent_id=?1 AND p.identity_incarnation=?2 AND (
        EXISTS(SELECT 1 FROM input_evidence_prune_tombstones t
          WHERE t.agent_id=?1 AND t.identity_incarnation=?2
            AND t.family='message' AND t.record_id=p.record_id)
        OR NOT EXISTS(SELECT 1 FROM messages m
          WHERE m.agent_id=?1 AND m.identity_incarnation=?2
            AND m.evidence_id=p.record_id)
    )
), headers AS NOT MATERIALIZED (
    SELECT m.evidence_id,m.message_id,m.message_seq,m.created_at,
           m.kind='task_result' AS is_result,
           CASE WHEN json_valid(m.payload_json) THEN CASE WHEN
               json_extract(m.payload_json,'$.origin.kind')='task'
               AND json_type(m.payload_json,'$.metadata.task_id')='text'
               THEN json_extract(m.payload_json,'$.metadata.task_id') END END AS task_id,
           COALESCE(CASE WHEN json_valid(m.payload_json) THEN CASE WHEN
               json_type(m.payload_json,'$.metadata.task_status')='text'
               THEN json_extract(m.payload_json,'$.metadata.task_status') END END,
               CASE m.kind WHEN 'task_status' THEN 'running'
                           WHEN 'task_result' THEN 'completed' END) AS task_status,
           m.input_evidence_revision AS revision,m.content_hash,
           0 AS pruned
    FROM messages m
    WHERE m.agent_id=?1 AND m.identity_incarnation=?2 AND m.input_evidence_revision>0
      AND NOT EXISTS(SELECT 1 FROM prunes p WHERE p.record_id=m.evidence_id)
      AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones t
        WHERE t.agent_id=?1 AND t.identity_incarnation=?2
          AND t.family='message' AND t.record_id=m.evidence_id)
    UNION ALL
    SELECT record_id,message_id,message_seq,created_at,is_result,task_id,message_status,
           prune_revision,NULL,1
    FROM prunes WHERE created_at IS NOT NULL
)";
const HISTORICAL_HEAD: &str = "SELECT evidence_id FROM headers
    WHERE task_id=?3 AND is_result=?4
    ORDER BY message_seq DESC,created_at DESC,message_id DESC,evidence_id ASC LIMIT 1";
const SOURCE_HEAD: &str = "SELECT evidence_id,revision,content_hash,
    CASE task_status
        WHEN 'running' THEN 'running' WHEN 'cancelling' THEN 'cancelling'
        WHEN 'completed' THEN 'completed' WHEN 'failed' THEN 'failed'
        WHEN 'cancelled' THEN 'cancelled' WHEN 'interrupted' THEN 'interrupted'
        ELSE 'queued' END,
    length(CAST(evidence_id AS BLOB))+COALESCE(length(CAST(content_hash AS BLOB)),0)
        +COALESCE(length(CAST(task_status AS BLOB)),0)+256,
    pruned FROM headers WHERE task_id IS NOT NULL";

// Transitional call sites. v130 owns Message qualification and no writer or
// read preparation needs a parallel Task inventory or registration.
pub(super) fn initialize_fresh_source_inventory_tx(
    _: &Transaction<'_>,
    _: &InputEvidenceScope,
) -> Result<()> {
    Ok(())
}
pub(super) fn initialize_source_inventory_tx(
    _: &Transaction<'_>,
    _: &InputEvidenceScope,
    _: Option<&str>,
    _: &[super::super::episode_snapshot::task_checkpoint::TaskContinuityCheckpoint],
) -> Result<()> {
    Ok(())
}
pub(super) fn source_inventory_initialized_tx(
    _: &Transaction<'_>,
    _: &InputEvidenceScope,
) -> Result<bool> {
    Ok(true)
}
pub(super) fn source_inventory_complete_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<bool> {
    // Migration preserves only verified sealed gaps, not the old inventory.
    tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM task_output_source_gaps
          WHERE agent_id=?1 AND identity_incarnation=?2 AND family='message')",
        params![scope.agent_id, scope.identity_incarnation],
        |row| row.get(0),
    )
    .map_err(Into::into)
}
pub(in crate::runtime_db) fn register_message_source_tx(
    _: &Transaction<'_>,
    _: &QualifiedInputEvidence,
) -> Result<()> {
    Ok(())
}

pub(super) fn message_source_task_id(message: &crate::types::MessageEnvelope) -> Option<&str> {
    if matches!(message.origin, MessageOrigin::Task { .. }) {
        message
            .metadata
            .as_ref()
            .and_then(|v| v.get("task_id"))
            .and_then(serde_json::Value::as_str)
    } else {
        None
    }
}

/// Finite normalized headers only. The original Task loader supplies actual
/// Host + combined Memory accounting through this callback before any String.
pub(super) fn observe_output_heads_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    tasks: &[&TaskFactLocator],
    mut charge: impl FnMut(usize, usize) -> Result<()>,
) -> Result<TaskOutputCoverage> {
    let mut timing = crate::diagnostics::attribution::TASK_OUTPUT_HEADS.start();
    timing.rows(tasks.len());
    ensure!(
        source_inventory_complete_tx(tx, scope)?,
        TaskSnapshotError::OutputSourcesIncomplete
    );
    // SQLite sorts NULL sequences last in DESC order.
    // The global window breaks exact ties
    // in evidence ID order, including legacy headers with a NULL message ID.
    // Store only the window positions of the first result and other source per
    // selected Task. Unavailable sources still participate in the ordering.
    charge(
        std::mem::size_of::<(&str, [Option<usize>; 2])>()
            .checked_add(64)
            .and_then(|size| size.checked_mul(tasks.len()))
            .context("Task output window selectors overflow")?,
        0,
    )?;
    let mut recent_heads = BTreeMap::new();
    for task in tasks {
        ensure!(
            task.scope == *scope && task.key.family == TaskFamily::Task,
            "Task output selector crossed namespace"
        );
        ensure!(
            recent_heads
                .insert(task.key.id.as_str(), [None; 2])
                .is_none(),
            "duplicate Task output selector"
        );
    }
    let mut message_ids = Vec::new();
    let mut statement = tx.prepare_cached(&format!(
        "{MESSAGE_HEADERS} SELECT evidence_id, task_id, is_result FROM headers
         ORDER BY message_seq DESC,created_at DESC,message_id ASC,evidence_id ASC LIMIT ?3"
    ))?;
    let mut rows = statement.query(params![
        scope.agent_id,
        scope.identity_incarnation,
        TASK_OUTPUT_RECENT_MESSAGES + 1,
    ])?;
    let mut is_exhaustive = true;
    while let Some(row) = rows.next()? {
        if message_ids.len() == TASK_OUTPUT_RECENT_MESSAGES {
            is_exhaustive = false;
            break;
        }
        let id = repositories::borrowed_payload(row)?;
        charge(id.len() + 128, 1)?;
        if let Some(task) = row.get_ref(1)?.as_str_or_null()? {
            if let Some(heads) = recent_heads.get_mut(task) {
                if let Some(result) = row.get::<_, Option<bool>>(2)? {
                    heads[usize::from(result)].get_or_insert(message_ids.len());
                }
            }
        }
        message_ids.push(id.to_owned());
    }
    drop(rows);
    drop(statement);
    let mut heads = BTreeMap::new();
    let mut missing_order = tx.prepare_cached(&format!(
        "{MESSAGE_HEADERS} SELECT EXISTS(SELECT 1 FROM prunes
          WHERE task_id=?3 AND (created_at IS NULL OR is_result IS NULL OR message_status IS NULL))"
    ))?;
    let mut recent_source = tx.prepare_cached(&format!(
        "{MESSAGE_HEADERS} {SOURCE_HEAD} AND evidence_id=?3"
    ))?;
    let mut historical_source = tx.prepare_cached(&format!(
        "{MESSAGE_HEADERS} {SOURCE_HEAD} AND evidence_id=({HISTORICAL_HEAD})"
    ))?;
    for task in tasks {
        let missing: bool = missing_order.query_row(
            params![scope.agent_id, scope.identity_incarnation, task.key.id],
            |row| row.get(0),
        )?;
        ensure!(!missing, TaskSnapshotError::OutputSourcesIncomplete);
        let [other, result] = recent_heads[task.key.id.as_str()];
        let selected = if let Some((index, place)) = result
            .map(|index| (index, TaskOutputSourcePlace::RecentResult))
            .or_else(|| other.map(|index| (index, TaskOutputSourcePlace::RecentOther)))
        {
            let mut rows = recent_source.query(params![
                scope.agent_id,
                scope.identity_incarnation,
                message_ids[index]
            ])?;
            let row = rows
                .next()?
                .context("Task output window source disappeared")?;
            Some(read_source_head(row, scope, place, &mut charge)?)
        } else {
            let mut selected = None;
            for (result, place) in [
                (true, TaskOutputSourcePlace::HistoricalResult),
                (false, TaskOutputSourcePlace::HistoricalOther),
            ] {
                let mut rows = historical_source.query(params![
                    scope.agent_id,
                    scope.identity_incarnation,
                    task.key.id,
                    result,
                ])?;
                if let Some(row) = rows.next()? {
                    selected = Some(read_source_head(row, scope, place, &mut charge)?);
                    break;
                }
            }
            selected
        };
        charge(read_preparation::encoded_metadata_bytes(task)? + 128, 1)?;
        let observed = TaskOutputHeadObservation {
            task: (*task).clone(),
            source: selected,
        };
        observed.validate(task)?;
        heads.insert(task.key.id.clone(), observed);
    }
    Ok(TaskOutputCoverage {
        window: Some(TaskOutputWindowObservation {
            message_ids,
            is_exhaustive,
        }),
        heads,
    })
}

fn read_source_head(
    row: &rusqlite::Row<'_>,
    scope: &InputEvidenceScope,
    place: TaskOutputSourcePlace,
    charge: &mut impl FnMut(usize, usize) -> Result<()>,
) -> Result<TaskOutputSourceHead> {
    charge(row.get(4)?, 1)?;
    let pruned: bool = row.get(5)?;
    let digest = if pruned {
        // The locator shape requires 64 hex digits. No content hash is kept
        // or implied by this sentinel; Pruned locators never authorize reads.
        "0000000000000000000000000000000000000000000000000000000000000000"
    } else {
        let digest = row
            .get_ref(2)?
            .as_str()?
            .strip_prefix("sha256:")
            .context("Message source hash algorithm")?;
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "Message source hash differs"
        );
        digest
    };
    let status: TaskStatus = serde_json::from_value(serde_json::Value::String(row.get(3)?))?;
    Ok(TaskOutputSourceHead {
        place,
        availability: if pruned {
            TaskOutputSourceAvailability::Pruned
        } else {
            TaskOutputSourceAvailability::Present
        },
        message: EvidenceLocator {
            scope: scope.clone(),
            key: InputEvidenceKey::new(
                InputEvidenceFamily::Message,
                repositories::borrowed_payload(row)?,
            ),
            revision: row.get(1)?,
            content_digest: digest.to_owned(),
        },
        message_status: status,
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "query_sources_tests.rs"]
mod tests;
