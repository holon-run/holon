//! Canonical queue/Task revision fence; no legacy Running birth association.
use super::*;

// Drive from the live queue and seek each Message by its exact address. An
// agent-only Message index would revisit inactive history for every queue row.
// This also fences receipt installation without reopening either body.
const FRONTIER: &str = "
FROM queue_entries q INDEXED BY idx_queue_entries_agent_status
CROSS JOIN messages m INDEXED BY idx_messages_agent_evidence
CROSS JOIN tasks t
WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted','dequeued','interjected')
  AND m.evidence_id=q.message_id AND m.agent_id=q.agent_id
  AND t.task_id=m.task_id AND t.owner_agent_id=m.agent_id
  AND m.identity_incarnation=?2 AND m.input_evidence_revision>0 AND m.kind='task_status'
  AND t.identity_incarnation=?2 AND t.task_publication_revision>0
  AND t.status IN ('queued','running','cancelling')
  AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones p
    WHERE p.agent_id=m.agent_id AND p.identity_incarnation=?2
      AND p.family='message' AND p.record_id=m.evidence_id)
  AND NOT EXISTS(SELECT 1 FROM task_prune_tombstones p
    WHERE p.family='task' AND p.record_id=t.task_id)";

pub(super) fn frontier_select() -> String {
    format!(
        "SELECT m.evidence_id,t.task_id,m.input_evidence_revision,
            t.revision,t.task_publication_revision,t.task_birth_seq {FRONTIER}
         ORDER BY m.evidence_id"
    )
}

pub(super) struct RunningFrontierRow {
    source_id: String,
    task_id: String,
    source_revision: u64,
    task_revision: u64,
    publication_revision: u64,
    task_birth: Option<u64>,
}

pub(super) fn prepare_frontier_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    material: &mut read_preparation::TaskReadMaterial<'_>,
) -> Result<Vec<RunningFrontierRow>> {
    let (count, bytes): (usize, usize) = tx.query_row(
        &format!(
            "SELECT COUNT(*),COALESCE(SUM(length(CAST(m.evidence_id AS BLOB))+
                length(CAST(t.task_id AS BLOB))+128),0) {FRONTIER}"
        ),
        params![scope.agent_id, scope.identity_incarnation],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    material.charge_ids(bytes, count)?;
    let mut statement = tx.prepare(&frontier_select())?;
    let mut rows = statement.query(params![scope.agent_id, scope.identity_incarnation])?;
    let mut frontier = Vec::with_capacity(count);
    while let Some(row) = rows.next()? {
        frontier.push(RunningFrontierRow {
            source_id: row.get(0)?,
            task_id: row.get(1)?,
            source_revision: row.get(2)?,
            task_revision: row.get(3)?,
            publication_revision: row.get(4)?,
            task_birth: row.get(5)?,
        });
    }
    Ok(frontier)
}

pub(super) fn frontier_matches_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    expected: &[RunningFrontierRow],
) -> Result<bool> {
    let mut statement = tx.prepare(&frontier_select())?;
    let mut rows = statement.query(params![scope.agent_id, scope.identity_incarnation])?;
    for previous in expected {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if row.get_ref(0)?.as_str()? != previous.source_id
            || row.get_ref(1)?.as_str()? != previous.task_id
            || row.get::<_, u64>(2)? != previous.source_revision
            || row.get::<_, u64>(3)? != previous.task_revision
            || row.get::<_, u64>(4)? != previous.publication_revision
            || row.get::<_, Option<u64>>(5)? != previous.task_birth
        {
            return Ok(false);
        }
    }
    Ok(rows.next()?.is_none())
}

// Existing snapshot callers receive no associations. Never read or decode a
// legacy Running body or current Task to reconstruct its expected birth.
pub(super) fn observe_tx(
    _tx: &Transaction<'_>,
    _scope: &InputEvidenceScope,
    _seed: Option<&str>,
    _fixed: &[super::super::episode_snapshot::task_checkpoint::TaskContinuityCheckpoint],
    _charge: impl FnMut(usize, usize) -> Result<()>,
) -> Result<TaskRunningSourceCoverage> {
    Ok(TaskRunningSourceCoverage::default())
}
