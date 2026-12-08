use super::*;

#[test]
fn startup_stop_inventory_keeps_original_retired_scope_and_validated_sequence_without_state_read(
) -> Result<()> {
    let (_dir, db, ledger) = fixture()?;
    let cancel = db.transaction(|tx| {
        stop(
            tx,
            &ledger,
            "inventory-cancel",
            TaskStopSignal::Cancel,
            true,
        )
    })?;
    let force =
        db.transaction(|tx| stop(tx, &ledger, "inventory-force", TaskStopSignal::Force, true))?;
    db.transaction(|tx|{
        // Explicit successor restore: discovery must neither rewrite the old
        // responsibility's scope nor decode this unrelated State body.
        tx.execute("UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',2) WHERE agent_id=?1",[&scope().agent_id])?;
        tx.execute("UPDATE agent_states SET payload_json='poisoned-successor-state' WHERE agent_id=?1",[&scope().agent_id])?;
        let inventory=pending_task_stop_scope_inventory_tx(tx)?;
        let selected=inventory.scopes().collect::<Vec<_>>();
        assert_eq!(selected,vec![(&scope(),2)]);assert_eq!(inventory.pending_effect_count(),2);
        // Actual body/whole receipt proof remains separate from discovery.
        let rows=load_pending_task_stops_tx(tx,&scope())?;
        assert_eq!(rows.records.iter().map(|r|r.effect_seq).collect::<Vec<_>>(),vec![cancel.effect_seq,force.effect_seq]);
        let successor:String=tx.query_row("SELECT payload_json FROM agent_states WHERE agent_id=?1",[&scope().agent_id],|r|r.get(0))?;
        assert_eq!(successor,"poisoned-successor-state");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn startup_stop_inventory_returns_pending_effect_count() -> Result<()> {
    let (_dir, db, ledger) = fixture()?;
    db.transaction(|tx| stop(tx, &ledger, "inventory-owned", TaskStopSignal::Cancel, true))?;
    let inventory = db.transaction(|tx| pending_task_stop_scope_inventory_tx(tx))?;
    assert_eq!(inventory.pending_effect_count(), 1);
    drop(inventory);
    Ok(())
}

#[test]
fn host_stop_inventory_reads_without_default_or_original_current_identity() -> Result<()> {
    let (_dir, db, ledger) = fixture()?;
    db.transaction(|tx| {
        stop(
            tx,
            &ledger,
            "host-inventory-original",
            TaskStopSignal::Cancel,
            true,
        )
    })?;
    db.transaction(|tx|{
        tx.execute("UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',2) WHERE agent_id=?1",[&scope().agent_id])?;
        tx.execute("UPDATE agent_states SET payload_json='poisoned-successor' WHERE agent_id=?1",[&scope().agent_id])?;
        let inventory=pending_task_stop_host_scope_inventory_tx(tx)?;
        assert_eq!(inventory.pending_effect_count(),1);
        assert_eq!(inventory.scopes().map(|(s,_)|s.clone()).collect::<Vec<_>>(),vec![scope()]);
        Ok(())
    })?;
    Ok(())
}
