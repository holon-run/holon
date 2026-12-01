use super::*;
use crate::diagnostics::resource_io::{assert_retryable_resource_error, ResourceReadMaterial};

/// Measured write-gate matrix (#4708). The warm publication is idempotent,
/// so the sentinel first pins the loader's exact pre-write admission total,
/// then the matrix proves every admission precedes the only SQL write and
/// that a bound one notch below the total fails retryably without touching
/// the database.
fn assert_measured_write_gate(
    db: &RuntimeDb,
    ledger: &InputEvidenceBudgetLedger,
    load: &SchedulingDomainLoadRequest,
) -> Result<()> {
    let before: String = db.connection()?.query_row(
        "SELECT coverage_json FROM scheduling_domain_current WHERE agent_id=?1",
        [&scope().agent_id],
        |row| row.get(0),
    )?;
    let aliases: Vec<(String, String, String)> = db
        .connection()?
        .prepare("SELECT family,record_id,availability FROM scheduling_domain_records ORDER BY family,record_id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    db.connection()?.execute_batch(
        "CREATE TRIGGER collection_sentinel_insert BEFORE INSERT ON scheduling_domain_current
         BEGIN SELECT RAISE(ABORT, 'collection sentinel reached'); END;
         CREATE TRIGGER collection_sentinel_update BEFORE UPDATE ON scheduling_domain_current
         BEGIN SELECT RAISE(ABORT, 'collection sentinel reached'); END;",
    )?;
    // The sentinel run observes the exact pre-write total: the write itself
    // never lands, so the database stays untouched by every matrix run.
    let total = {
        let phase = ResourceReadMaterial::with_test_limits(ledger, &scope(), 1 << 52, 1 << 32)?;
        let _entry = phase.enter();
        let error = db
            .transaction(|tx| prepare_scheduling_domain_snapshot_tx(tx, &scope(), load, ledger))
            .err()
            .context("SQL sentinel did not stop the loader")?;
        assert!(
            format!("{error:#}").contains("collection sentinel reached"),
            "{error:#}"
        );
        phase.finish()?
    };
    assert!(ResourceReadMaterial::active_guard()?.is_none());
    for (bytes, records) in [
        (total.0, 1 << 32),
        (total.0 - 8, 1 << 32),
        (1 << 52, total.1),
        (1 << 52, total.1 - 8),
    ] {
        let phase = ResourceReadMaterial::with_test_limits(ledger, &scope(), bytes, records)?;
        let error = {
            let _entry = phase.enter();
            db.transaction(|tx| prepare_scheduling_domain_snapshot_tx(tx, &scope(), load, ledger))
                .err()
                .context("SQL sentinel did not stop the loader")?
        };
        let text = format!("{error:#}");
        let reached = text.contains("collection sentinel reached");
        let exhausted = bytes < total.0 || records < total.1;
        if exhausted {
            assert!(!reached, "{text}");
            assert_retryable_resource_error(&error);
            assert_retryable_resource_error(&phase.finish().unwrap_err());
        } else {
            assert!(reached, "{text}");
            assert_eq!(phase.finish()?, total);
        }
        assert!(ResourceReadMaterial::active_guard()?.is_none());
        let after: String = db.connection()?.query_row(
            "SELECT coverage_json FROM scheduling_domain_current WHERE agent_id=?1",
            [&scope().agent_id],
            |row| row.get(0),
        )?;
        assert_eq!(after, before);
        let after_aliases: Vec<(String, String, String)> = db
            .connection()?
            .prepare("SELECT family,record_id,availability FROM scheduling_domain_records ORDER BY family,record_id")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(after_aliases, aliases);
        drop(phase);
        assert_eq!(ledger.report()?.observed_bytes, 0);
    }
    db.connection()?.execute_batch(
        "DROP TRIGGER collection_sentinel_insert; DROP TRIGGER collection_sentinel_update;",
    )?;
    Ok(())
}

#[test]
fn live_history_prior_and_pruned_copies_use_original_phase_before_sql_writes() -> Result<()> {
    for variant in ["live", "history", "prior", "pruned"] {
        let id = format!("collection-{variant}-{}", "x".repeat(1024));
        let active = variant == "live";
        let (_home, db) = legacy(true, |tx| {
            repositories::upsert_timer_tx(
                tx,
                &timer(
                    &id,
                    if active {
                        TimerStatus::Active
                    } else {
                        TimerStatus::Completed
                    },
                ),
            )
        })?;
        let ledger = ledger()?;
        let mut load = request();
        load.capture.history_limit = 1;
        let previous = db.transaction(|tx| {
            prepare_scheduling_domain_snapshot_tx(tx, &scope(), &load, &ledger)?.require_current()
        })?;
        drop(previous);
        assert_eq!(ledger.report()?.observed_bytes, 0);
        if active || variant == "prior" {
            load.capture.history_limit = 0;
        }
        if variant == "pruned" {
            // #4708: retirement is the canonical row's removal; the rebuilt
            // publication keeps a Pruned observation without any alias row.
            db.transaction(|tx| {
                tx.execute("DELETE FROM timers WHERE timer_id=?1", [&id])?;
                Ok(())
            })?;
        }
        assert_measured_write_gate(&db, &ledger, &load)?;
        assert_eq!(ledger.report()?.observed_bytes, 0);
    }
    Ok(())
}

#[test]
fn wake_parent_and_input_root_copies_use_original_phase_before_alias_write() -> Result<()> {
    let timer_id = format!("completed-parent-{}", "x".repeat(1024));
    let message_id = format!("pending-message-{}", "y".repeat(1024));
    let (_home, db) = legacy(true, |tx| {
        repositories::upsert_timer_tx(tx, &timer(&timer_id, TimerStatus::Completed))?;
        wake(tx, &timer_id, &message_id, 3)
    })?;
    let ledger = ledger()?;
    let mut load = request();
    load.capture.history_limit = 0;
    let previous = db.transaction(|tx| {
        prepare_scheduling_domain_snapshot_tx(tx, &scope(), &load, &ledger)?.require_current()
    })?;
    let wakes = previous.resident.coverage().pending_wakes.clone();
    assert_eq!(wakes.len(), 1);
    assert_eq!(
        previous.input_roots,
        BTreeSet::from([InputEvidenceKey::new(
            InputEvidenceFamily::Message,
            &message_id
        )])
    );
    drop(previous);
    assert_measured_write_gate(&db, &ledger, &load)?;
    // Real Input installation must retain the wake root and the original phase
    // after the temporary Scheduling snapshot and TLS entry are gone.
    let mut state = AgentState::new(&scope().agent_id);
    state.pending = 1;
    let input = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
        query: None,
        mandatory_roots: BTreeSet::new(),
        windows: vec![],
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: load.record_limit,
        byte_limit: load.byte_limit,
    };
    let phase = ResourceReadMaterial::new(&ledger, &scope())?;
    let weak = Arc::downgrade(&phase.guard()?);
    let installed = {
        let _entry = phase.enter();
        db.transaction(|tx| {
            crate::runtime_db::input_preparation::prepare_input_with_scheduling_tx(
                tx,
                &scope(),
                &state,
                &input,
                12,
                &ledger,
                &load.capture,
            )
        })?
    };
    assert!(ResourceReadMaterial::active_guard()?.is_none());
    phase.finish()?;
    let root = InputEvidenceKey::new(InputEvidenceFamily::Message, &message_id);
    assert!(installed.inputs.mandatory_roots().contains(&root));
    let input_capture = installed.inputs.capture()?;
    assert!(input_capture.lookup(&root)?.is_some());
    drop(input_capture);
    drop(phase);
    assert!(weak.upgrade().is_some());
    let last = installed.scheduling.clone();
    let capture = last.capture(&load.capture)?;
    assert_eq!(
        capture.pending_wake(&timer_id)?.unwrap().message_id,
        message_id
    );
    drop(installed);
    drop(last);
    assert!(weak.upgrade().is_some());
    drop(capture);
    assert!(weak.upgrade().is_none());
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}
