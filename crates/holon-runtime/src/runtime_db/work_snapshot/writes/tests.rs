use super::super::tests::fresh;
use super::*;

#[test]
fn original_work_proof_reuses_canonical_state_and_rejects_changed_final_state() -> Result<()> {
    let (_home, db) = fresh()?;
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    let request = WorkDomainLoadRequest {
        capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
        record_limit: 1024,
        byte_limit: 1024 * 1024,
    };
    let decoded = db.transaction(|tx| {
        let keys = BTreeSet::new();
        let proof = prepare_work_write_tx(tx, &scope, &keys)?;
        let read = ContextDurableRead::new(tx, &scope.agent_id)
            .scope_read_using_decode(proof.decoded_state.as_ref())?;
        let original = read.facts().state.as_ref().unwrap();
        let before: i64 = tx.query_row("SELECT total_changes()", [], |row| row.get(0))?;
        for _ in 0..2 {
            let snapshot = preflight_work_write_snapshot_tx(tx, &proof, &request)?.require_current()?;
            assert!(Arc::ptr_eq(original, snapshot.facts.state.as_ref().unwrap()));
        }
        assert_eq!(tx.query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0))?, before);
        register_work_writes_tx(tx, &proof, &keys, &BTreeSet::new(),
            original, &request)?;
        tx.execute("UPDATE agent_states SET payload_json=json_set(payload_json,'$.total_input_tokens',17) WHERE agent_id=?1",
            [&scope.agent_id])?;
        let error = register_work_writes_tx(tx, &proof, &keys, &BTreeSet::new(), original, &request)
            .err().context("changed State reused its original decode")?;
        assert!(error.to_string().contains("exact final canonical State"), "{error:#}");
        Ok(proof.decoded_state.clone().unwrap())
    })?;
    drop(decoded);
    Ok(())
}

#[test]
fn original_work_proof_checks_coverage_presence_and_revision() -> Result<()> {
    let (_home, db) = fresh()?;
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM work_domain_current WHERE agent_id=?1",
            params![scope.agent_id],
        )?;
        let before = prepare_work_write_tx(tx, &scope, &BTreeSet::new())?;
        validate_coverage_revision_tx(tx, &before)?;
        // A missing row uses logical revision 1. Inserting a row at
        // revision 1 must not pass the observed absence fence.
        loader::persist_coverage(tx, &scope, &empty_coverage(1))?;
        assert!(validate_coverage_revision_tx(tx, &before).is_err());
        let observed = prepare_work_write_tx(tx, &scope, &BTreeSet::new())?;
        validate_coverage_revision_tx(tx, &observed)?;
        loader::persist_coverage(tx, &scope, &empty_coverage(2))?;
        assert!(validate_coverage_revision_tx(tx, &observed).is_err());
        Ok(())
    })
}
