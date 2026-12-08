use super::*;

#[test]
fn selected_domain_moves_metadata_and_preserves_capture_facts() -> Result<()> {
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let original = resident(true).with_budget(ledger)?;
    let expected = original.capture()?;
    let scope_address = original.scope().agent_id.as_ptr();
    let windows_address = original.coverage().windows.as_ptr();
    let turn_address = original
        .coverage()
        .turn_transcript_keys
        .keys()
        .next()
        .unwrap()
        .as_ptr();
    let record = Arc::downgrade(&expected.records[0]);
    let captured = original.into_capture()?;
    assert_eq!(captured.scope.agent_id.as_ptr(), scope_address);
    assert_eq!(captured.windows.as_ptr(), windows_address);
    assert_eq!(
        captured
            .turn_transcript_keys
            .keys()
            .next()
            .unwrap()
            .as_ptr(),
        turn_address
    );
    assert_eq!(captured.scope, expected.scope);
    assert_eq!(captured.windows, expected.windows);
    assert_eq!(captured.execution, expected.execution);
    assert_eq!(
        captured.recovery_source_absences,
        expected.recovery_source_absences
    );
    assert_eq!(captured.unavailable, expected.unavailable);
    assert_eq!(captured.turn_transcript_keys, expected.turn_transcript_keys);
    assert_eq!(captured.message_turn_keys, expected.message_turn_keys);
    assert_eq!(captured.records, expected.records);
    assert!(Arc::ptr_eq(&captured.records[0], &expected.records[0]));
    assert_eq!(captured.protocol_state()?, expected.protocol_state()?);
    drop(expected);
    assert!(record.upgrade().is_some());
    drop(captured);
    assert!(record.upgrade().is_none());
    Ok(())
}

#[test]
fn request_transfer_keeps_original_qualification() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        InputEvidenceLoadRequest, InputWindowRequest,
    };

    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let original = resident(true).with_budget(ledger)?;
    let request = InputEvidenceLoadRequest {
        query: None,
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 1,
        }],
        mandatory_roots: BTreeSet::new(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: 8,
        byte_limit: 4096,
    };
    let selected = original.capture_for_request(&request)?;
    assert_eq!(selected.records.len(), 1);
    assert_eq!(selected.records[0].locator.key.id, "b");
    let selected_record = Arc::clone(&selected.records[0]);
    drop(selected);
    let captured = original.capture_for_request(&request)?;
    assert!(Arc::ptr_eq(&captured.records[0], &selected_record));
    Ok(())
}
