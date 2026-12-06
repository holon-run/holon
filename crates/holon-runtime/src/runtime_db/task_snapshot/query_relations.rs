//! Query relations projected from generation-owned Task rows.
use super::*;

const OWNED_TASKS: &str = "FROM tasks t
    WHERE t.owner_agent_id=?1 AND t.identity_incarnation=?2 AND t.task_publication_revision>0
      AND NOT EXISTS(SELECT 1 FROM task_prune_tombstones p
        WHERE p.family='task' AND p.record_id=t.task_id)";
const REPLY_TASKS: &str = "AND t.kind='agent_message_wait' AND t.status='completed'
   AND CASE WHEN json_valid(t.payload_json) THEN
       json_type(t.payload_json,'$.detail.message_id')='text'
       AND json_extract(t.payload_json,'$.detail.message_id')=?3 END";

/// Assign an immutable birth sequence after the original write claims a new
/// canonical Task. Updates and imports never call this in their write paths.
pub(super) fn record_birth_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    task_id: &str,
) -> Result<()> {
    let seq = holon_storage::sequences::allocate_runtime_sequence_tx(
        tx,
        "task_birth",
        &birth_scope_key(scope),
    )?;
    let affected = tx.execute(
        "UPDATE tasks SET task_birth_seq=?4
         WHERE task_id=?3 AND owner_agent_id=?1 AND identity_incarnation=?2
           AND task_publication_revision>0 AND task_birth_seq IS NULL",
        params![scope.agent_id, scope.identity_incarnation, task_id, seq],
    )?;
    ensure!(affected == 1, "Task birth lacks a new canonical Task");
    Ok(())
}

fn birth_scope_key(scope: &InputEvidenceScope) -> String {
    format!("{}:{}", scope.identity_incarnation, scope.agent_id)
}

pub(super) fn observe_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    query: &TaskQuerySelection,
    material: &mut read_preparation::TaskReadMaterial<'_>,
) -> Result<TaskQueryCoverage> {
    let cursor: u64 = tx
        .query_row(
            "SELECT last_value FROM runtime_sequences WHERE domain='task_birth' AND scope_key=?1",
            [birth_scope_key(scope)],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let mut result = TaskQueryCoverage {
        birth_cursor: Some(cursor),
        ..Default::default()
    };
    if let Some(after) = query.birth_after {
        ensure!(
            after <= cursor,
            "Task query birth cursor exceeds accepted high water"
        );
        let (count, bytes): (usize, usize) = tx.query_row(
            &format!("SELECT COUNT(*),COALESCE(SUM(length(CAST(t.task_id AS BLOB))+256),0) {OWNED_TASKS} AND t.task_birth_seq>?3"),
            params![scope.agent_id, scope.identity_incarnation, after],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        material.charge_ids(bytes, count)?;
        let mut statement = tx.prepare(&format!(
            "SELECT t.task_id,t.task_birth_seq {OWNED_TASKS} AND t.task_birth_seq>?3
             ORDER BY t.task_birth_seq,t.task_id"
        ))?;
        for row in statement.query_map(
            params![scope.agent_id, scope.identity_incarnation, after],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
        )? {
            let (id, seq) = row?;
            ensure!(
                !id.is_empty() && seq > after && seq <= cursor,
                "Task query birth row differs"
            );
            ensure!(
                result.born_task_seqs.insert(id, seq).is_none(),
                "Task query birth is duplicate"
            );
        }
        ensure!(
            result.born_task_seqs.len() == count,
            "Task query birth set changed within original view"
        );
        result.birth_after = Some(after);
    }
    for reply in &query.reply_message_ids {
        ensure!(!reply.is_empty(), "Task query reply selector is empty");
        let members = format!(
            "SELECT t.task_id {OWNED_TASKS} {REPLY_TASKS}
             UNION ALL
             SELECT record_id FROM task_prune_tombstones
             WHERE agent_id=?1 AND identity_incarnation=?2
               AND family='task' AND reply_message_id=?3"
        );
        let (count, bytes): (usize, usize) = tx.query_row(
            &format!("SELECT COUNT(*),COALESCE(SUM(length(CAST(task_id AS BLOB))+256),0) FROM ({members})"),
            params![scope.agent_id, scope.identity_incarnation, reply],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        material.charge_ids(
            bytes
                .checked_add(reply.len() + 256)
                .context("Task reply selector bytes overflow")?,
            count.checked_add(1).context("Task reply count overflow")?,
        )?;
        let mut statement = tx.prepare(&members)?;
        let ids = statement
            .query_map(
                params![scope.agent_id, scope.identity_incarnation, reply],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        ensure!(
            ids.len() == count && ids.iter().all(|id| !id.is_empty()),
            "Task reply relation changed within original view"
        );
        result.reply_task_ids.insert(reply.clone(), ids);
    }
    for turn in &query.parent_turn_ids {
        super::monitor_relations::observe_parent_turn_tx(tx, scope, turn, material, &mut result)?;
    }
    Ok(result)
}
