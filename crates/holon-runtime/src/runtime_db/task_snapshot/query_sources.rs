//! Task output order and source identity come from generation-owned Messages.
use super::*;
use crate::{
    runtime::resident_input_evidence::EvidenceLocator,
    types::{MessageOrigin, TaskStatus},
};

const OWNED_MESSAGE: &str = "m.agent_id=?1 AND m.identity_incarnation=?2
    AND m.input_evidence_revision>0
    AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones t
      WHERE t.agent_id=?1 AND t.identity_incarnation=?2
        AND t.family='message' AND t.record_id=m.evidence_id)";
// Match the typed origin and metadata checks, including old Task-origin
// Messages whose kind was neither TaskStatus nor TaskResult.
pub(super) const TASK_SOURCE_ID: &str = "CASE WHEN json_valid(m.payload_json) THEN CASE WHEN
    json_extract(m.payload_json,'$.origin.kind')='task'
    AND json_type(m.payload_json,'$.metadata.task_id')='text'
    THEN json_extract(m.payload_json,'$.metadata.task_id') END END";
const SOURCE_HEAD: &str = "SELECT evidence_id,input_evidence_revision,content_hash,
    CASE task_status
        WHEN 'running' THEN 'running' WHEN 'cancelling' THEN 'cancelling'
        WHEN 'completed' THEN 'completed' WHEN 'failed' THEN 'failed'
        WHEN 'cancelled' THEN 'cancelled' WHEN 'interrupted' THEN 'interrupted'
        ELSE 'queued' END,
    length(CAST(evidence_id AS BLOB))+COALESCE(length(CAST(content_hash AS BLOB)),0)
        +COALESCE(length(CAST(task_status AS BLOB)),0)+256
    FROM source";
const SOURCE_COLUMNS: &str = "m.evidence_id,m.input_evidence_revision,m.content_hash,
    COALESCE(CASE WHEN json_valid(m.payload_json) THEN CASE WHEN
       json_type(m.payload_json,'$.metadata.task_status')='text'
       THEN json_extract(m.payload_json,'$.metadata.task_status') END END,
       CASE m.kind WHEN 'task_status' THEN 'running'
                   WHEN 'task_result' THEN 'completed' END) AS task_status";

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
    // SQLite sorts NULL sequences last in DESC order.
    // Keep the all-Message window (including unrelated acknowledgements), but
    // limit scalar extraction to its bounded canonical keys.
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
        "WITH recent AS MATERIALIZED (
            SELECT m.evidence_id,m.message_seq,m.created_at,m.message_id FROM messages m
            WHERE {OWNED_MESSAGE}
            ORDER BY m.message_seq DESC,m.created_at DESC,m.message_id ASC,m.evidence_id ASC
            LIMIT ?3
         ) SELECT r.evidence_id,
             {TASK_SOURCE_ID},
             m.kind='task_result'
         FROM recent r LEFT JOIN messages m ON ?4 AND m.evidence_id=r.evidence_id
         ORDER BY r.message_seq DESC,r.created_at DESC,r.message_id ASC,r.evidence_id ASC"
    ))?;
    let mut rows = statement.query(params![
        scope.agent_id,
        scope.identity_incarnation,
        TASK_OUTPUT_RECENT_MESSAGES + 1,
        !tasks.is_empty(),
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
    let mut recent_source = tx.prepare_cached(&format!(
        "WITH source AS (SELECT {SOURCE_COLUMNS} FROM messages m
          WHERE m.evidence_id=?3 AND {OWNED_MESSAGE}) {SOURCE_HEAD}"
    ))?;
    // The guarded predicate, equality keys and ordering match the v131
    // partial expression index. Ordinary Messages are not scanned per Task.
    let mut historical_source = tx.prepare_cached(&format!(
        "WITH source AS (SELECT {SOURCE_COLUMNS} FROM messages m
          WHERE m.evidence_id=(
              SELECT m.evidence_id FROM messages m
              WHERE {OWNED_MESSAGE} AND ({TASK_SOURCE_ID}) IS NOT NULL
                AND ({TASK_SOURCE_ID})=?3 AND (m.kind='task_result')=?4
              ORDER BY m.message_seq DESC,m.created_at DESC,m.message_id DESC,m.evidence_id ASC
              LIMIT 1
          )) {SOURCE_HEAD}"
    ))?;
    for task in tasks {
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
    let digest = row
        .get_ref(2)?
        .as_str()?
        .strip_prefix("sha256:")
        .context("Message source hash algorithm")?;
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Message source hash differs"
    );
    let status: TaskStatus = serde_json::from_value(serde_json::Value::String(row.get(3)?))?;
    Ok(TaskOutputSourceHead {
        place,
        availability: TaskOutputSourceAvailability::Present,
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
