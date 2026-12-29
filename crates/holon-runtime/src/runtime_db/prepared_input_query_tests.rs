use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_input_evidence::ValidatedInputEvidenceCut,
};
use crate::runtime_db::{
    input_evidence_snapshot::{
        prepare_input_evidence_snapshot_tx, InputEvidenceBootstrapSnapshot,
        InputEvidenceLoadRequest,
    },
    task_snapshot::TaskDomainLoadRequest,
    work_snapshot::WorkDomainLoadRequest,
};
use std::collections::BTreeMap;

fn prepared_query(
    f: &Fixture,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<(ValidatedInputEvidenceCut, InputEvidenceLoadRequest)> {
    let request = native_query_request(ledger, Some(0));
    let InputEvidenceBootstrapSnapshot::Current(snapshot) =
        f.db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &f.scope, &request))?
    else {
        anyhow::bail!("fixture requires a current scope");
    };
    Ok((snapshot.resident.with_budget(ledger.clone())?, request))
}

fn commit(
    f: &Fixture,
    prepared: &PreparedInputEvidence,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<InputMutationExecution<InputEvidenceCommit<PreparedEvidenceValue>>> {
    f.db.evidence()
        .commit_prepared_input_evidence_with_task_budget(
            prepared,
            &WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: 65_536,
                byte_limit: 64 * 1024 * 1024,
            },
            &TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                record_limit: 65_536,
                byte_limit: 64 * 1024 * 1024,
            },
            ledger,
            None,
        )
}

#[test]
fn original_query_birth_frontier_advances_monotonically_and_preserves_old_capture() -> Result<()> {
    let f = Fixture::new()?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let (original, request) = prepared_query(&f, &ledger)?;
    let empty = original.capture_for_request(&request)?;
    let record = f.transcript();
    let key = InputEvidenceKey::new(Family::Transcript, &record.id);
    let prepared = PreparedInputEvidence::transcript(
        f.scope.clone(),
        "query-publication".into(),
        f.at,
        record.clone(),
    )?;
    let InputMutationExecution::Committed { receipt, .. } = commit(&f, &prepared, &ledger)? else {
        anyhow::bail!("original publication must commit");
    };
    let (next, _) = prepared_query(&f, &ledger)?;
    let captured = next.capture_for_request(&request)?;
    let query = captured.query.as_ref().context("published query")?;
    assert_eq!(query.birth_after, Some(0));
    assert_eq!(query.birth_cursor, 1);
    assert_eq!(query.born, BTreeMap::from([(1, key.clone())]));
    assert_eq!(captured.records.len(), 1);
    assert!(captured.lookup(&key)?.is_some());
    assert_eq!(empty.query.as_ref().unwrap().birth_cursor, 0);
    assert!(empty.records.is_empty());
    // Receiptless Transcript re-commit is an idempotent no-op without advancing birth.
    let InputMutationExecution::Committed {
        receipt: replay, ..
    } = commit(&f, &prepared, &ledger)?
    else {
        anyhow::bail!("receiptless Transcript re-commit must succeed as no-op");
    };
    assert!(!replay.outcome.applied);
    assert_eq!(receipt.outcome.result, replay.outcome.result);
    assert_eq!(f.birth_cursor()?, Some(1));

    let mut second_record = record.clone();
    second_record.id.push_str("-second");
    let second_key = InputEvidenceKey::new(Family::Transcript, &second_record.id);
    let second = PreparedInputEvidence::transcript(
        f.scope.clone(),
        "query-publication-second".into(),
        f.at,
        second_record,
    )?;
    let InputMutationExecution::Committed { .. } = commit(&f, &second, &ledger)? else {
        anyhow::bail!("second birth must commit");
    };
    let (next2, _) = prepared_query(&f, &ledger)?;
    let captured2 = next2.capture_for_request(&request)?;
    let query2 = captured2.query.as_ref().context("second complete query")?;
    assert_eq!(query2.birth_cursor, 2);
    assert_eq!(
        query2.born,
        BTreeMap::from([(1, key.clone()), (2, second_key)])
    );
    assert_eq!(
        captured2.records.len(),
        2,
        "old query-only body remains rooted"
    );
    assert!(captured2.lookup(&key)?.is_some());
    assert_eq!(query.birth_cursor, 1, "old capture keeps its own cut");
    let noop = PreparedInputEvidence::transcript(
        f.scope.clone(),
        "query-publication-noop".into(),
        f.at,
        record,
    )?;
    let InputMutationExecution::Committed { receipt, .. } = commit(&f, &noop, &ledger)? else {
        anyhow::bail!("new descriptor preserves original successful no-op");
    };
    assert!(!receipt.outcome.applied);
    let (after_noop, _) = prepared_query(&f, &ledger)?;
    assert_eq!(
        after_noop.capture_for_request(&request)?.query.as_ref(),
        Some(query2)
    );
    drop((original, next, after_noop, next2, captured2, empty, request));
    drop(f);
    assert!(captured.lookup(&key)?.is_some());
    drop(captured);
    Ok(())
}

#[test]
fn original_query_publication_receipt_fault_rolls_back_and_preserves_prepared_baseline(
) -> Result<()> {
    let f = Fixture::new()?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let (original, request) = prepared_query(&f, &ledger)?;
    f.db.connection()?.execute_batch(
        "CREATE TRIGGER reject_query_receipt AFTER INSERT ON transcript_entries BEGIN SELECT RAISE(ABORT,'query receipt fault'); END;",
    )?;
    let prepared = PreparedInputEvidence::transcript(
        f.scope.clone(),
        "query-publication-fault".into(),
        f.at,
        f.transcript(),
    )?;
    let error = commit(&f, &prepared, &ledger).expect_err("original receipt fault");
    assert!(
        format!("{error:#}").contains("query receipt fault"),
        "{error:#}"
    );
    for table in ["transcript_entries", "input_mutation_receipts"] {
        assert_eq!(f.count(table)?, 0, "{table}");
    }
    assert_eq!(f.transcript_birth_count()?, 0);
    assert_eq!(f.birth_cursor()?, None);
    assert_eq!(
        original
            .capture_for_request(&request)?
            .query
            .unwrap()
            .birth_cursor,
        0
    );
    drop((original, request));
    Ok(())
}

#[test]
fn prepared_birth_query_loads_on_a_query_only_reader_without_initializing_missing_metadata(
) -> Result<()> {
    let f = Fixture::new()?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let (_original, request) = prepared_query(&f, &ledger)?;
    assert_eq!(f.birth_cursor()?, None);
    let read_without_cursor = f.db.read_for_preparation(|tx| {
        crate::runtime_db::input_evidence_snapshot::load_input_evidence_snapshot_tx(
            tx, &f.scope, &request,
        )
    })?;
    let InputEvidenceBootstrapSnapshot::Current(read_without_cursor) = read_without_cursor else {
        anyhow::bail!("expected qualified current input without cursor row")
    };
    assert_eq!(
        read_without_cursor.resident.query_coverage()?.birth_cursor,
        0
    );
    assert_eq!(f.birth_cursor()?, None);
    Ok(())
}
