use super::*;
use crate::runtime_db::scheduling_snapshot::tests::{ledger, legacy, request, scope};

#[test]
fn input_preparation_reuses_canonical_context_state_and_rejects_drift() -> Result<()> {
    let (_home, db) = legacy(true, |_| Ok(()))?;
    let ledger = ledger()?;
    let scope = scope();
    let request = request();
    let prepared = db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        let prepared = prepare_scheduling_with_context_scope_tx(
            tx,
            &scope,
            &request,
            &ledger,
            ScopeLiveness::ActiveOnly,
            &read,
        )?
        .require_current()?;
        assert!(Arc::ptr_eq(
            prepared.facts.state.as_ref().unwrap(),
            read.facts().state.as_ref().unwrap(),
        ));
        tx.execute(
            "UPDATE agent_states SET control_revision=control_revision+1",
            [],
        )?;
        let error = prepare_scheduling_with_context_scope_tx(
            tx,
            &scope,
            &request,
            &ledger,
            ScopeLiveness::ActiveOnly,
            &read,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "context scope changed after its validated read"
        );
        Ok(prepared)
    })?;
    drop(prepared);
    Ok(())
}

#[test]
fn scheduling_state_sizing_preserves_exact_canonical_decode_errors() -> Result<()> {
    for payload in ["{", "not JSON", "[", "null", "[]", "{\"id\":4,"] {
        let (_home, db) = legacy(true, |_| Ok(()))?;
        let scope = scope();
        let expected = repositories::decode_agent_state_payload(payload).unwrap_err();
        db.transaction(|tx| {
            tx.execute("UPDATE agent_states SET payload_json=?1", [payload])?;
            let actual = scope_facts(tx, &scope, ScopeLiveness::ActiveOnly)
                .err()
                .context("malformed State unexpectedly accepted")?;
            assert_eq!(format!("{actual:#}"), format!("{expected:#}"), "{payload}");
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn validated_scheduling_scope_moves_original_state_without_another_decode() -> Result<()> {
    let (_home, db) = legacy(true, |_| Ok(()))?;
    let scope = scope();
    db.transaction(|tx| {
        let read = read_scope_facts(tx, &scope, ScopeLiveness::ActiveOnly)?;
        let original = read.facts().state.as_ref().unwrap().id.as_ptr();
        let facts = read.into_facts(tx, &scope, ScopeLiveness::ActiveOnly)?;
        assert_eq!(facts.state.as_ref().unwrap().id.as_ptr(), original);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn validated_scheduling_scope_rejects_another_transaction_and_scope() -> Result<()> {
    let (_home, db) = legacy(true, |_| Ok(()))?;
    let (_other_home, other) = legacy(true, |_| Ok(()))?;
    let scope = scope();
    db.transaction(|tx| {
        let mut read = Some(read_scope_facts(tx, &scope, ScopeLiveness::ActiveOnly)?);
        other.transaction(|other_tx| {
            let error = read
                .take()
                .expect("one cross-transaction attempt")
                .into_facts(other_tx, &scope, ScopeLiveness::ActiveOnly)
                .unwrap_err();
            assert_eq!(
                error.to_string(),
                "Scheduling scope read belongs to another transaction or scope"
            );
            Ok(())
        })?;
        let read = read_scope_facts(tx, &scope, ScopeLiveness::ActiveOnly)?;
        let mut foreign = scope.clone();
        foreign.identity_incarnation += 1;
        assert_eq!(
            read.into_facts(tx, &foreign, ScopeLiveness::ActiveOnly)
                .unwrap_err()
                .to_string(),
            "Scheduling scope read belongs to another transaction or scope"
        );
        let read = read_scope_facts(tx, &scope, ScopeLiveness::ActiveOnly)?;
        assert_eq!(
            read.into_facts(tx, &scope, ScopeLiveness::ActiveOrDeletingRecovery)
                .unwrap_err()
                .to_string(),
            "Scheduling scope read belongs to another transaction or scope"
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn validated_scheduling_scope_rejects_in_transaction_canonical_drift() -> Result<()> {
    for sql in [
        "UPDATE agent_states SET control_revision=control_revision+1",
        "UPDATE agent_states SET payload_json='not JSON'",
        "UPDATE agent_identities SET payload_json='not JSON'",
        "UPDATE agent_identities SET status='deleting'",
    ] {
        let (_home, db) = legacy(true, |_| Ok(()))?;
        let scope = scope();
        db.transaction(|tx| {
            let read = read_scope_facts(tx, &scope, ScopeLiveness::ActiveOnly)?;
            tx.execute(sql, [])?;
            assert_eq!(
                read.into_facts(tx, &scope, ScopeLiveness::ActiveOnly)
                    .unwrap_err()
                    .to_string(),
                "Scheduling scope changed after its validated read",
                "{sql}"
            );
            Ok(())
        })?;
    }
    Ok(())
}
