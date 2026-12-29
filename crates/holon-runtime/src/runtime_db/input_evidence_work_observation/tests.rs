use super::*;
#[test]
fn canonical_work_presence_distinguishes_absence_unowned_and_pruned() -> Result<()> {
    let mut db = rusqlite::Connection::open_in_memory()?;
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE execution_protocol_work_items(agent_id TEXT,work_item_id TEXT,identity_incarnation INTEGER,input_evidence_revision INTEGER);
                          CREATE TABLE input_evidence_prune_tombstones(agent_id TEXT,identity_incarnation INTEGER,family TEXT,record_id TEXT,prune_revision INTEGER);")?;
    let scope = InputEvidenceScope {
        agent_id: "agent".into(),
        identity_incarnation: 1,
    };
    let other_scope = InputEvidenceScope {
        identity_incarnation: 2,
        ..scope.clone()
    };
    let key = Key::new(Family::WorkExecution, "work");
    let roots = BTreeSet::from([key.clone()]);
    let binding = Binding { seed_id: None };
    let absent = load_tx(&tx, &scope, &binding, &roots, &BTreeSet::new())?;
    assert_eq!(absent["work"].presence, ExecutionWorkPresence::Absent);
    tx.execute(
        "INSERT INTO execution_protocol_work_items VALUES('agent','work',NULL,NULL)",
        [],
    )?;
    assert!(canonical_observation(&tx, &scope, "work")?.is_none());
    canonical_input::write_tx(&tx, &scope, &key)?;
    assert_eq!(
        canonical_observation(&tx, &scope, "work")?
            .unwrap()
            .presence,
        ExecutionWorkPresence::Present
    );
    assert!(canonical_observation(&tx, &other_scope, "work")?.is_none());
    tx.execute_batch(
        "DELETE FROM execution_protocol_work_items;
                          INSERT INTO input_evidence_prune_tombstones
                            (agent_id,identity_incarnation,family,record_id,prune_revision)
                          VALUES('agent',1,'work_execution','work',2);",
    )?;
    let delta = load_tx(&tx, &scope, &binding, &roots, &BTreeSet::new())?;
    assert_eq!(delta["work"].presence, ExecutionWorkPresence::Pruned);
    assert_eq!(delta["work"].revision, 2);
    assert_eq!(
        canonical_observation(&tx, &other_scope, "work")?
            .unwrap()
            .presence,
        ExecutionWorkPresence::Absent
    );
    Ok(())
}
