use super::*;

#[test]
fn resolved_wait_scan_rotates_past_unchanged_prefix() -> Result<()> {
    let mut db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE runtime_metadata(key TEXT PRIMARY KEY,value,created_at,updated_at);
         CREATE TABLE execution_protocol_work_items(agent_id,work_item_id,lifecycle_state,payload_json);
         CREATE TABLE wait_conditions(agent_id,wait_condition_id,status,payload_json);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<129)
         INSERT INTO execution_protocol_work_items
           SELECT 'a',printf('w%03d',i),'waiting',json_object('state',
             json_object('wait',json_object('wait_id',printf('w%03d',i)))) FROM n;
         INSERT INTO wait_conditions
           SELECT agent_id,work_item_id,'resolved',json_object('kind','external')
           FROM execution_protocol_work_items;",
    )?;
    let tx = db.transaction()?;
    assert_eq!(next_batch_tx(&tx, None, Utc::now())?.len(), 128);
    tx.commit()?;
    let tx = db.transaction()?;
    let tail = next_batch_tx(&tx, None, Utc::now())?;
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].1, "w129");
    tx.commit()?;
    assert_eq!(
        next_batch_tx(&db.transaction()?, None, Utc::now())?[0].1,
        "w001"
    );
    Ok(())
}
