//! The Task schema cut freezes metadata, independently of Episode/body rights.
use super::*;

fn admit_row(bytes: usize) -> Result<()> {
    bytes
        .checked_add(1024)
        .and_then(|n| n.checked_mul(8))
        .context("fixed TaskStatus source material overflow")?;
    Ok(())
}

fn table_observed(tx: &Transaction<'_>, table: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )?)
}

pub(in crate::runtime_db) fn capture_status_sources_upgrade_tx(tx: &Transaction<'_>) -> Result<()> {
    let initialized: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_status_source_inventory WHERE singleton=1 AND sealed=1)",
        [],
        |row| row.get(0),
    )?;
    if initialized {
        return Ok(());
    }
    let control_observed = table_observed(tx, "control_cancellation_obligations")?;
    let delegation_observed = table_observed(tx, "work_item_delegations")?;
    tx.execute("INSERT INTO task_status_source_inventory(singleton,control_observed,delegation_observed,sealed) VALUES(1,?1,?2,0)", params![control_observed,delegation_observed])?;
    if control_observed {
        let mut query = tx.prepare("SELECT length(CAST(agent_id AS BLOB))+length(CAST(command_id AS BLOB))+length(CAST(obligation_id AS BLOB))+length(CAST(target_identity AS BLOB))+length(CAST(target_json AS BLOB))+length(CAST(target_generation_json AS BLOB))+length(CAST(completion_evidence_json AS BLOB))+length(CAST(updated_at AS BLOB)),agent_id,identity_incarnation,command_id,obligation_id FROM control_cancellation_obligations WHERE target_kind='worktree' AND state='completed' ORDER BY agent_id,identity_incarnation,command_id,obligation_id")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            admit_row(row.get(0)?)?;
            let (agent, incarnation, command, obligation): (String, u64, String, String) =
                (row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?);
            let valid: bool = tx.query_row("SELECT json_valid(target_json) AND json_valid(target_generation_json) AND json_valid(completion_evidence_json) FROM control_cancellation_obligations WHERE agent_id=?1 AND identity_incarnation=?2 AND command_id=?3 AND obligation_id=?4", params![agent,incarnation,command,obligation], |row| row.get(0))?;
            ensure!(valid, "fixed TaskStatus Control source JSON is invalid");
            // Preserve the original overlay's normalized candidate predicate,
            // then its decoded target-kind/identity checks. Generation JSON is
            // taken from the same target payload the original reader decoded.
            tx.execute("INSERT INTO task_status_fixed_controls(agent_id,identity_incarnation,command_id,obligation_id,task_id,target_generation_json,fields_json,updated_at)
                SELECT c.agent_id,c.identity_incarnation,c.command_id,c.obligation_id,c.target_identity,json_extract(c.target_json,'$.target_generation'),
                 COALESCE((SELECT json_group_object(e.key,CASE e.type WHEN 'object' THEN json(e.value) WHEN 'array' THEN json(e.value) WHEN 'true' THEN json('true') WHEN 'false' THEN json('false') WHEN 'null' THEN json('null') ELSE e.value END)
                   FROM json_each(c.completion_evidence_json,'$.detail.worktree') e WHERE e.key IN ('cleanup_status','cleanup_reason','cleanup_error','auto_cleaned_up','changed_files','retained_for_review','actual_branch','branch_cleanup_status','branch_cleanup_error')),'{}'),c.updated_at
                FROM control_cancellation_obligations c WHERE c.agent_id=?1 AND c.identity_incarnation=?2 AND c.command_id=?3 AND c.obligation_id=?4
                 AND json_extract(c.target_json,'$.target_kind')='worktree' AND json_extract(c.target_json,'$.target_identity')=c.target_identity",
                params![agent,incarnation,command,obligation])?;
        }
    }
    if delegation_observed {
        let mut query = tx.prepare("SELECT length(CAST(delegation_id AS BLOB))+length(CAST(child_agent_id AS BLOB))+length(CAST(parent_work_item_id AS BLOB))+length(CAST(child_work_item_id AS BLOB))+length(CAST(payload_json AS BLOB))+length(CAST(created_at AS BLOB))+length(CAST(updated_at AS BLOB)),delegation_id FROM work_item_delegations ORDER BY delegation_id")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            admit_row(row.get(0)?)?;
            let id: String = row.get(1)?;
            let valid: bool = tx.query_row(
                "SELECT json_valid(payload_json) FROM work_item_delegations WHERE delegation_id=?1",
                [&id],
                |row| row.get(0),
            )?;
            ensure!(valid, "fixed TaskStatus delegation JSON is invalid");
            let agrees: bool = tx.query_row("SELECT COALESCE(json_extract(payload_json,'$.delegation_id')=delegation_id AND json_extract(payload_json,'$.child_agent_id')=child_agent_id AND json_extract(payload_json,'$.parent_work_item_id')=parent_work_item_id AND json_extract(payload_json,'$.child_work_item_id')=child_work_item_id,0) FROM work_item_delegations WHERE delegation_id=?1", [&id], |row| row.get(0))?;
            ensure!(
                agrees,
                "fixed TaskStatus delegation normalized metadata differs"
            );
            tx.execute("INSERT INTO task_status_fixed_delegations(delegation_id,child_agent_id,parent_work_item_id,child_work_item_id,created_at,updated_at) SELECT delegation_id,child_agent_id,parent_work_item_id,child_work_item_id,created_at,updated_at FROM work_item_delegations WHERE delegation_id=?1", [&id])?;
        }
    }
    let mut hash = Sha256::new();
    for (kind, sql) in [
        ("control", "SELECT length(CAST(json_array(agent_id,identity_incarnation,command_id,obligation_id,task_id,target_generation_json,fields_json,updated_at) AS BLOB)),json_array(agent_id,identity_incarnation,command_id,obligation_id,task_id,target_generation_json,fields_json,updated_at) FROM task_status_fixed_controls ORDER BY agent_id,identity_incarnation,command_id,obligation_id"),
        ("delegation", "SELECT length(CAST(json_array(delegation_id,child_agent_id,parent_work_item_id,child_work_item_id,created_at,updated_at) AS BLOB)),json_array(delegation_id,child_agent_id,parent_work_item_id,child_work_item_id,created_at,updated_at) FROM task_status_fixed_delegations ORDER BY delegation_id"),
    ] {
        hash.update(kind.as_bytes());
        let mut query = tx.prepare(sql)?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let size: usize = row.get(0)?;
            admit_row(size)?;
            let encoded: String = row.get(1)?;
            ensure!(encoded.len() == size, "fixed TaskStatus seal size differs");
            hash.update(u64::try_from(size)?.to_le_bytes());
            hash.update(encoded.as_bytes());
        }
    }
    tx.execute("INSERT INTO task_status_control_sources(agent_id,identity_incarnation,command_id,obligation_id,task_id,target_generation_json,fields_json,updated_at) SELECT agent_id,identity_incarnation,command_id,obligation_id,task_id,target_generation_json,fields_json,updated_at FROM task_status_fixed_controls", [])?;
    tx.execute("INSERT INTO task_status_delegation_sources(delegation_id,child_agent_id,parent_work_item_id,child_work_item_id,created_at,updated_at) SELECT delegation_id,child_agent_id,parent_work_item_id,child_work_item_id,created_at,updated_at FROM task_status_fixed_delegations", [])?;
    let changed = tx.execute("UPDATE task_status_source_inventory SET control_count=(SELECT COUNT(*) FROM task_status_fixed_controls),delegation_count=(SELECT COUNT(*) FROM task_status_fixed_delegations),metadata_digest=?1,sealed=1 WHERE singleton=1 AND sealed=0", [format!("{:x}",hash.finalize())])?;
    ensure!(changed == 1, "fixed TaskStatus source seal changed");
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
