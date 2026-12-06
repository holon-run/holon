//! Parent-Turn status headers from owned Task rows without Task body decoding.
use super::*;
use crate::types::{TaskRecord, TaskStatus};

/// Historical fixed-inventory migration digest.
pub(in crate::runtime_db) fn task_header_digest(
    task: &TaskRecord,
    content: &str,
    projection: &str,
) -> Result<String> {
    let parent = task
        .detail
        .as_ref()
        .and_then(|d| d.get("parent_turn_id"))
        .and_then(serde_json::Value::as_str);
    header_digest(&task.id, parent, &task.status, content, projection)
}
fn header_digest(
    id: &str,
    parent: Option<&str>,
    status: &TaskStatus,
    content: &str,
    projection: &str,
) -> Result<String> {
    super::super::input_mutation_receipts::canonical_command_digest(&(
        id, parent, status, content, projection,
    ))
}
const PARENT_ROWS: &str = "FROM tasks t
 WHERE t.owner_agent_id=?1 AND t.identity_incarnation=?2 AND t.task_publication_revision>0
 AND CASE WHEN json_valid(t.payload_json) THEN
   json_type(t.payload_json,'$.detail.parent_turn_id')='text'
   AND json_extract(t.payload_json,'$.detail.parent_turn_id')=?3 END
 AND NOT EXISTS(SELECT 1 FROM task_prune_tombstones p
   WHERE p.family='task' AND p.record_id=t.task_id)";

pub(super) fn observe_parent_turn_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    turn: &str,
    material: &mut read_preparation::TaskReadMaterial<'_>,
    result: &mut TaskQueryCoverage,
) -> Result<()> {
    ensure!(!turn.is_empty(), "parent Turn Task selector is empty");
    let projection = projection_sql(tx, TaskFamily::Task)?;
    let (count, bytes): (usize, usize) = tx.query_row(
        &format!(
            "SELECT COUNT(*),COALESCE(SUM(length(CAST(task_id AS BLOB))+
                    length(CAST(status AS BLOB))+length(CAST(payload_json AS BLOB))+
                    length(CAST({projection} AS BLOB))+length(CAST(owner_agent_id AS BLOB))+512),0)
                   {PARENT_ROWS}"
        ),
        params![scope.agent_id, scope.identity_incarnation, turn],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    // Four retained copies plus the maximum JSON string escaping, before IDs,
    // status/digest strings, map nodes or scope copies are acquired.
    material.charge_ids(
        bytes
            .checked_mul(8)
            .and_then(|n| n.checked_add(turn.len() + 256))
            .context("parent Turn header bytes overflow")?,
        count
            .checked_mul(14)
            .and_then(|n| n.checked_add(1))
            .context("parent Turn header records overflow")?,
    )?;
    let mut headers = BTreeMap::new();
    let mut query = tx.prepare(&format!(
        "SELECT task_id,status,task_publication_revision,payload_json,{projection}
         {PARENT_ROWS} ORDER BY task_id"
    ))?;
    let mut rows = query.query(params![scope.agent_id, scope.identity_incarnation, turn])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let status: TaskStatus = serde_json::from_value(serde_json::Value::String(row.get(1)?))?;
        let revision: u64 = row.get(2)?;
        let content = digest(row.get_ref(3)?.as_str()?.as_bytes());
        let projection = digest(row.get_ref(4)?.as_str()?.as_bytes());
        ensure!(
            !id.is_empty() && revision > 0,
            "parent Turn Task metadata key/revision differs"
        );
        let header = TaskParentTurnHeader {
            task: TaskFactLocator {
                scope: scope.clone(),
                key: TaskKey::new(TaskFamily::Task, &id),
                revision,
                content_digest: content,
                projection_digest: projection,
            },
            parent_turn_id: turn.to_owned(),
            status,
            availability: TaskAvailability::Present,
        };
        ensure!(
            headers.insert(id, header).is_none(),
            "duplicate parent Turn Task header"
        );
    }
    ensure!(
        headers.len() == count,
        "parent Turn Task relation changed within original view"
    );
    result.parent_turn_tasks.insert(turn.to_owned(), headers);
    const PRUNED: &str = "FROM task_prune_tombstones
        WHERE agent_id=?1 AND identity_incarnation=?2 AND family='task' AND parent_turn_id=?3";
    let (count, bytes): (usize, usize) = tx.query_row(
        &format!("SELECT COUNT(*),COALESCE(SUM(length(CAST(record_id AS BLOB))+256),0) {PRUNED}"),
        params![scope.agent_id, scope.identity_incarnation, turn],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count > 0 {
        material.charge_ids(
            bytes
                .checked_add(turn.len() + 256)
                .context("pruned parent Turn bytes overflow")?,
            count
                .checked_add(1)
                .context("pruned parent Turn count overflow")?,
        )?;
        let mut stmt = tx.prepare(&format!("SELECT record_id {PRUNED}"))?;
        let ids = stmt
            .query_map(
                params![scope.agent_id, scope.identity_incarnation, turn],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        ensure!(
            ids.len() == count,
            "pruned parent Turn Task relation differs"
        );
        result.pruned_parent_turn_tasks.insert(turn.to_owned(), ids);
    }
    Ok(())
}
