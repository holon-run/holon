use super::*;

#[test]
fn birth_sequences_are_private_history_by_exact_agent_id() -> Result<()> {
    let (_dir, db) = fixture()?;
    db.transaction(|tx| {
        tx.execute_batch(
            "INSERT INTO runtime_sequences (domain,scope_key,last_value) VALUES
               ('task_birth','a',3),('input_evidence_birth','a',7),('task_birth','b',5),
               ('task_birth','1:a',11),('other','a',13);",
        )?;
        Ok(())
    })?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    let archive = export_private_history(&db, "a", 1)?;
    let rows = archive["tables"]["runtime_sequences"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (domain, value) in [("task_birth", 3), ("input_evidence_birth", 7)] {
        assert!(rows.iter().any(|row| row
            == &serde_json::json!({
                "domain": domain, "scope_key": "a", "last_value": value
            })));
    }
    purge_private_history(&db, "a", 1, Utc::now())?;
    assert_private_history_cleared(&db, "a")?;
    db.transaction(|tx| {
        let remaining: i64 = tx.query_row(
            "SELECT COUNT(*) FROM runtime_sequences
             WHERE (domain='task_birth' AND scope_key IN ('b','1:a'))
                OR (domain='other' AND scope_key='a')",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining, 3);
        tx.execute(
            "INSERT INTO runtime_sequences VALUES('task_birth','a',7)",
            [],
        )?;
        let mut next = identity_tx(tx, "a")?;
        next.incarnation += 1;
        next.status = AgentRegistryStatus::Active;
        let error = upsert_agent_identity_tx(tx, &next).unwrap_err();
        assert!(error
            .to_string()
            .contains("private history remains in runtime_sequences"));
        Ok(())
    })?;
    let error = assert_private_history_cleared(&db, "a").unwrap_err();
    assert!(error
        .to_string()
        .contains("private history remains in runtime_sequences"));
    Ok(())
}
