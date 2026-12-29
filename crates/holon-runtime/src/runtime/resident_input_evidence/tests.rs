use chrono::{DateTime, Utc};

use super::*;

mod capture_transfer_tests;
mod required_keys_tests;

#[test]
fn borrowed_lookup_preserves_exact_absence_and_family() -> Result<()> {
    let mut captured = resident(true).capture()?;
    captured
        .unavailable
        .insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, "gone"));
    let record = captured
        .lookup_borrowed(InputEvidenceFamily::Turn, "a")?
        .unwrap();
    assert!(Arc::ptr_eq(record, &captured.records[0]));
    assert!(captured
        .lookup_borrowed(InputEvidenceFamily::Turn, "gone")?
        .is_none());
    for (family, id) in [
        (InputEvidenceFamily::Message, "a"),
        (InputEvidenceFamily::Message, "gone"),
        (InputEvidenceFamily::Turn, "unknown"),
    ] {
        let error = captured.lookup_borrowed(family, id).unwrap_err();
        assert_eq!(
            error.downcast_ref::<InputEvidenceReadError>(),
            Some(&InputEvidenceReadError::NeedsPreparation(
                InputEvidenceKey::new(family, id)
            ))
        );
    }
    Ok(())
}

fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    }
}
fn turn(id: &str, index: u64) -> Arc<QualifiedInputEvidence> {
    let record = TurnRecord::new("agent-a", id, index);
    Arc::new(QualifiedInputEvidence {
        locator: EvidenceLocator {
            scope: scope(),
            key: InputEvidenceKey::new(InputEvidenceFamily::Turn, id),
            revision: 1,
            content_digest: format!("digest-{id}"),
        },
        record: PreparedInputEvidence::Turn(record),
        created_at: "2026-10-12T00:00:00Z".into(),
        order_sequence: None,
        turn_index: Some(index),
        owner: Some(TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        }),
        resident_bytes: 128,
        attempt_turn_keys: None,
    })
}
fn completion_head() -> Arc<QualifiedInputEvidence> {
    let mut brief = crate::types::BriefRecord::new(
        "agent-a",
        crate::types::BriefKind::Result,
        "completion body",
        None,
        None,
    );
    brief.id = "completion".into();
    let mut qualified = turn("completion", 3).as_ref().clone();
    qualified.record = PreparedInputEvidence::Brief(brief);
    qualified.locator.key = qualified.record.key();
    Arc::new(qualified)
}
#[test]
fn turn_snapshot_references_exact_replay_and_activation_dependencies() -> Result<()> {
    let mut record = TurnRecord::new("agent-a", "replay", 2);
    record.replay = Some(crate::types::TurnReplayProvenance {
        source_message_id: "anchor".into(),
        source_turn_id: "previous".into(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: None,
    });
    let lineage = BTreeSet::from([
        InputEvidenceKey::new(InputEvidenceFamily::Message, "anchor"),
        InputEvidenceKey::new(InputEvidenceFamily::Turn, "previous"),
    ]);
    assert_eq!(
        PreparedInputEvidence::Turn(record.clone()).references(),
        lineage
    );
    record.idle_input_batch = Some(crate::types::IdleInputBatchRecord {
        anchor_message_id: "anchor".into(),
        activation_id: Some("activation-replay".into()),
        sender_agent_id: "operator".into(),
        cutoff: "2026-10-26T00:00:00Z".parse()?,
        max_items: 1,
        max_bytes: 1,
        rendered_bytes: 0,
        items: Vec::new(),
    });
    let activation = InputEvidenceKey::new(InputEvidenceFamily::Attempt, "activation-replay");
    let mut expected = lineage.clone();
    expected.insert(activation.clone());
    assert_eq!(
        PreparedInputEvidence::Turn(record.clone()).references(),
        expected
    );
    record.replay = None;
    assert_eq!(
        PreparedInputEvidence::Turn(record.clone()).references(),
        BTreeSet::from([activation])
    );
    record.idle_input_batch.as_mut().unwrap().activation_id = None;
    assert!(PreparedInputEvidence::Turn(record).references().is_empty());
    Ok(())
}
fn resident(exhaustive: bool) -> ValidatedInputEvidenceCut {
    let a = turn("a", 1);
    let b = turn("b", 2);
    ValidatedInputEvidenceCut::bootstrap(
        scope(),
        vec![a.clone(), b.clone()],
        InputEvidenceCoverage {
            selected_completion_brief_ids: Default::default(),
            completion_source_observations: Default::default(),
            recovery_source_absences: Default::default(),
            replay_source_absences: Default::default(),
            recovery_lineage_messages: Default::default(),
            execution: ExecutionInputCoverage::default(),
            windows: vec![InputWindowCoverage {
                selector: InputWindowSelector::GlobalTurns,
                limit: 2,
                keys: vec![b.locator.key.clone(), a.locator.key.clone()],
                is_exhaustive: exhaustive,
            }],
            mandatory_roots: BTreeSet::new(),
            turn_transcript_keys: BTreeMap::from([
                ("a".into(), BTreeSet::new()),
                ("b".into(), BTreeSet::new()),
            ]),
            message_turn_keys: BTreeMap::new(),
            unavailable: BTreeSet::new(),
            record_limit: 8,
            byte_limit: 4096,
        },
    )
    .unwrap()
}

#[test]
fn selection_preflight_preserves_capture_and_owning_ledger() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        InputEvidenceLoadRequest, InputWindowRequest,
    };
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let original = resident(true).with_budget(ledger)?;
    let request = InputEvidenceLoadRequest {
        query: None,
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 2,
        }],
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: 8,
        byte_limit: 4096,
    };
    let record = original.domain.records().values().next().unwrap();
    let references = Arc::strong_count(record);
    original.validate_prepared_request(&request)?;
    assert_eq!(Arc::strong_count(record), references);
    let captured = original.capture_for_request(&request)?;
    assert!(captured
        .records
        .iter()
        .any(|candidate| Arc::ptr_eq(candidate, record)));
    drop(captured);
    let mut missing = request.clone();
    missing
        .mandatory_roots
        .insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, "missing"));
    assert!(original.validate_prepared_request(&missing).is_err());
    let mut narrow = request;
    narrow.byte_limit = 1;
    original.validate_prepared_request(&narrow)?;
    assert!(original.capture_for_request(&narrow).is_ok());
    Ok(())
}

#[test]
fn window_projection_recall_insert_and_actual_trim_invalidate_without_replacement() -> Result<()> {
    let mut warm = resident(true);
    let a = warm.domain.records()[&InputEvidenceKey::new(InputEvidenceFamily::Turn, "a")].clone();
    warm.merge_output_recall_records(BTreeMap::from([(a.locator.key.clone(), a)]))?;
    let changed = turn("a", 4);
    assert!(warm
        .merge_output_recall_records(BTreeMap::from([(changed.locator.key.clone(), changed)]))
        .unwrap_err()
        .to_string()
        .contains("cannot replace another published Input version"));

    let recalled = turn("recalled", 0);
    let key = recalled.locator.key.clone();
    warm.merge_output_recall_records(BTreeMap::from([(key.clone(), recalled)]))?;
    assert!(warm.window_projection.is_none());
    warm.domain
        .coverage_mut()
        .turn_transcript_keys
        .insert("recalled".into(), BTreeSet::new());
    warm.output_recall_roots.insert(key.clone());
    warm.trim_and_validate()?;
    assert!(warm.domain.records().contains_key(&key));
    warm.output_recall_roots.clear();
    warm.trim_and_validate()?;
    assert!(!warm.domain.records().contains_key(&key));
    assert!(warm.window_projection.is_none());
    Ok(())
}

#[test]
fn validated_selection_preserves_capture_trim_and_corruption_rejection() -> Result<()> {
    let mut original = resident(true);
    let selected = original.validated_required_keys()?;
    assert_eq!(*selected, original.required_keys()?);
    assert!(Arc::ptr_eq(&selected, &original.validated_required_keys()?));
    let mut uncached = original.clone();
    uncached.validated_keys = None;
    assert_eq!(*uncached.validated_required_keys()?, *selected);
    let extra = turn("unselected", 3);
    let extra_key = extra.locator.key.clone();
    original
        .domain
        .records_mut()
        .insert(extra_key.clone(), extra);
    original.trim_and_validate()?;
    assert!(!original.domain.records().contains_key(&extra_key));
    assert_eq!(*original.validated_required_keys()?, *selected);
    let captured = original.capture()?;
    for id in ["a", "b"] {
        assert!(captured
            .lookup_borrowed(InputEvidenceFamily::Turn, id)?
            .is_some());
    }
    assert!(captured
        .lookup_borrowed(InputEvidenceFamily::Turn, "unselected")
        .is_err());
    // Deliberately corrupt an unpublished candidate, not a cached view.
    original.validated_keys = None;
    original
        .domain
        .records_mut()
        .remove(&InputEvidenceKey::new(InputEvidenceFamily::Turn, "a"));
    assert!(original.validated_required_keys().is_err());
    assert!(original.capture().is_err());
    assert!(original.trim_and_validate().is_err());
    assert!(original.validated_keys.is_none());
    Ok(())
}
#[test]
fn completion_closure_visits_each_key_path_once_on_cyclic_input() -> Result<()> {
    use crate::types::{MessageBody, MessageKind, MessageOrigin, Priority};
    let messages = ["m1", "m2", "m3", "m4", "m5"];
    let mut owning = turn("a", 1).as_ref().clone();
    let PreparedInputEvidence::Turn(record) = &mut owning.record else {
        unreachable!()
    };
    record.input_message_ids = messages.iter().map(|id| (*id).to_string()).collect();
    let owning = Arc::new(owning);
    let mut records = vec![owning.clone()];
    for id in messages {
        let mut envelope = MessageEnvelope::new(
            "agent-a",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: format!("body {id}"),
            },
        );
        envelope.id = id.to_string();
        let mut qualified = turn("a", 1).as_ref().clone();
        qualified.record = PreparedInputEvidence::Message(envelope);
        qualified.locator.key = qualified.record.key();
        qualified.turn_index = None;
        qualified.owner = None;
        records.push(Arc::new(qualified));
    }
    let turn_key = owning.locator.key.clone();
    let mut resident = ValidatedInputEvidenceCut::bootstrap(
        scope(),
        records,
        InputEvidenceCoverage {
            selected_completion_brief_ids: Default::default(),
            completion_source_observations: Default::default(),
            recovery_source_absences: Default::default(),
            replay_source_absences: Default::default(),
            recovery_lineage_messages: Default::default(),
            execution: ExecutionInputCoverage::default(),
            windows: Vec::new(),
            mandatory_roots: BTreeSet::from([InputEvidenceKey::new(
                InputEvidenceFamily::Message,
                messages[0],
            )]),
            turn_transcript_keys: BTreeMap::from([("a".to_string(), BTreeSet::new())]),
            message_turn_keys: messages
                .iter()
                .map(|id| ((*id).to_string(), Some(turn_key.id.clone())))
                .collect(),
            unavailable: BTreeSet::new(),
            record_limit: messages.len() + 1,
            byte_limit: 4096,
        },
    )?;
    let expected = std::iter::once(turn_key)
        .chain(
            messages
                .iter()
                .map(|id| InputEvidenceKey::new(InputEvidenceFamily::Message, *id)),
        )
        .collect::<BTreeSet<_>>();
    assert_eq!(resident.required_keys()?, expected);
    assert_eq!(resident.validated_required_keys()?.as_ref(), &expected);
    // Every strict root is also an initial root. Repeated scheduling must
    // neither change the selected graph nor spend the path limit again.
    resident.domain.coverage_mut().mandatory_roots = expected.clone();
    assert_eq!(resident.required_keys()?, expected);
    assert_eq!(resident.validated_required_keys()?.as_ref(), &expected);
    // The owning Turn is reachable again through each of its input
    // messages. That (key, path) pair adds no key, and revisiting it made
    // the old traversal re-expand the same record for every message.
    let limit = resident.coverage().record_limit;
    resident.domain.coverage_mut().record_limit = expected.len() - 1;
    assert_eq!(resident.required_keys()?, expected);
    resident.domain.coverage_mut().record_limit = limit;
    Ok(())
}
#[test]
fn request_capture_does_not_pin_other_resident_mandatory_inputs() {
    let mut original = resident(true);
    original
        .domain
        .coverage_mut()
        .mandatory_roots
        .insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, "a"));
    let unselected = Arc::downgrade(
        original
            .domain
            .records()
            .get(&InputEvidenceKey::new(InputEvidenceFamily::Turn, "a"))
            .unwrap(),
    );
    let request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            crate::runtime_db::input_evidence_snapshot::InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 1,
            },
        ],
        mandatory_roots: BTreeSet::new(),
        record_limit: 8,
        byte_limit: 4096,
    };
    let captured = original.capture_for_request(&request).unwrap();
    assert_eq!(captured.records.len(), 1);
    assert_eq!(captured.records[0].locator.key.id, "b");
    assert_eq!(captured.turn_transcript_keys.len(), 1);
    drop(original);
    assert!(unselected.upgrade().is_none());
    assert_eq!(captured.records[0].locator.key.id, "b");
}

#[test]
fn request_capture_rejects_missing_roots() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest;

    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let original = resident(true).with_budget(ledger)?;
    for missing in [
        InputEvidenceKey::new(InputEvidenceFamily::WorkExecution, "a"),
        InputEvidenceKey::new(InputEvidenceFamily::Turn, "missing"),
    ] {
        let request = InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: BTreeSet::from([
                InputEvidenceKey::new(InputEvidenceFamily::Turn, "a"),
                missing.clone(),
            ]),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit: 8,
            byte_limit: 4096,
        };
        let error = original.capture_for_request(&request).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<InputEvidenceReadError>(),
            Some(InputEvidenceReadError::NeedsPreparation(key)) if key == &missing
        ));
    }
    Ok(())
}

#[test]
fn request_capture_checks_completion_and_window_selectors() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        InputEvidenceLoadRequest, InputWindowRequest,
    };

    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let original = resident(true).with_budget(ledger)?;
    let mut request = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: BTreeSet::from([InputEvidenceKey::new(InputEvidenceFamily::Turn, "a")]),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: BTreeSet::from(["a".into()]),
        record_limit: 8,
        byte_limit: 4096,
    };
    // An existing same-ID Turn does not prepare the completion-head selector.
    let error = original.capture_for_request(&request).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<InputEvidenceReadError>(),
        Some(InputEvidenceReadError::NeedsPreparation(key))
            if key.family == InputEvidenceFamily::Brief && key.id == "a"
    ));
    request.selected_completion_brief_ids.clear();
    for (selector, limit) in [
        (InputWindowSelector::RecentBriefs, 1),
        (InputWindowSelector::GlobalTurns, 3),
    ] {
        request.windows = vec![InputWindowRequest { selector, limit }];
        let error = original.capture_for_request(&request).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<InputEvidenceReadError>(),
            Some(InputEvidenceReadError::WindowNotPrepared)
        ));
    }
    request.windows[0].limit = 1;
    request.windows.push(request.windows[0].clone());
    let error = original.capture_for_request(&request).unwrap_err();
    assert!(error
        .to_string()
        .contains("duplicate input request selector"));
    request.windows.pop();

    let captured = original.capture_for_request(&request)?;
    assert_eq!(captured.records.len(), 2);
    Ok(())
}

#[test]
fn scheduler_frontier_selects_each_family_without_qualifying_missing_bodies() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest;

    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let mut original = resident(true).with_budget(ledger)?;
    original.domain.coverage_mut().execution.initialized = true;
    original
        .domain
        .coverage_mut()
        .execution
        .open_attempt_ids
        .insert("a".into());
    original
        .domain
        .coverage_mut()
        .execution
        .nonterminal_work_item_ids
        .insert("a".into());
    original
        .domain
        .coverage_mut()
        .mandatory_roots
        .insert(InputEvidenceKey::new(
            InputEvidenceFamily::Message,
            "queued",
        ));
    let mut request = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: 8,
        byte_limit: 4096,
    };
    request.extend_admitted_roots(|| original.scheduler_execution_roots())?;
    assert_eq!(
        request.mandatory_roots,
        BTreeSet::from([
            InputEvidenceKey::new(InputEvidenceFamily::Attempt, "a"),
            InputEvidenceKey::new(InputEvidenceFamily::WorkExecution, "a"),
        ]),
    );
    let error = original.capture_for_request(&request).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<InputEvidenceReadError>(),
        Some(InputEvidenceReadError::NeedsPreparation(key))
            if key.id == "a"
                && matches!(key.family, InputEvidenceFamily::Attempt | InputEvidenceFamily::WorkExecution)
    ));
    Ok(())
}

#[test]
fn prepared_request_root_borrows_only_declared_covered_addresses() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest;
    use crate::types::{MessageBody, MessageKind, MessageOrigin, Priority};

    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let mut original = resident(true);
    let mut message = MessageEnvelope::new(
        "agent-a",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "binding source".into(),
        },
    );
    message.id = "a".into();
    let mut qualified = turn("a", 1).as_ref().clone();
    qualified.record = PreparedInputEvidence::Message(message);
    qualified.locator.key = qualified.record.key();
    qualified.turn_index = None;
    qualified.owner = None;
    let message = Arc::new(qualified);
    let turn_key = InputEvidenceKey::new(InputEvidenceFamily::Turn, "a");
    let unavailable = InputEvidenceKey::new(InputEvidenceFamily::Message, "unavailable");
    original
        .domain
        .records_mut()
        .insert(message.locator.key.clone(), message.clone());
    original
        .domain
        .coverage_mut()
        .message_turn_keys
        .insert("a".into(), None);
    original.domain.coverage_mut().mandatory_roots =
        BTreeSet::from([message.locator.key.clone(), turn_key]);
    original.trim_and_validate()?;
    let original = original.with_budget(ledger)?;
    let mut request = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: original.coverage().mandatory_roots.clone(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: 8,
        byte_limit: 4096,
    };
    let borrowed = original
        .lookup_prepared_request_root(&request, InputEvidenceFamily::Message, "a")?
        .unwrap();
    assert!(Arc::ptr_eq(borrowed, &message));
    let borrowed_turn = original
        .lookup_prepared_request_root(&request, InputEvidenceFamily::Turn, "a")?
        .unwrap();
    assert!(matches!(
        borrowed_turn.record,
        PreparedInputEvidence::Turn(_)
    ));
    for (family, id) in [
        (InputEvidenceFamily::Brief, "a"),
        (InputEvidenceFamily::Turn, "b"),
        (InputEvidenceFamily::Message, "unavailable"),
    ] {
        assert!(original
            .lookup_prepared_request_root(&request, family, id)?
            .is_none());
    }
    request
        .mandatory_roots
        .insert(InputEvidenceKey::new(InputEvidenceFamily::Brief, "a"));
    assert!(original
        .lookup_prepared_request_root(&request, InputEvidenceFamily::Message, "a")?
        .is_none());
    request
        .mandatory_roots
        .remove(&InputEvidenceKey::new(InputEvidenceFamily::Brief, "a"));
    let captured = original.capture_for_request(&request)?;
    assert!(Arc::ptr_eq(
        captured
            .lookup_borrowed(InputEvidenceFamily::Message, "a")?
            .unwrap(),
        &message,
    ));
    request.mandatory_roots.insert(unavailable);
    assert!(original
        .lookup_prepared_request_root(&request, InputEvidenceFamily::Message, "a")?
        .is_none());
    assert!(original.capture_for_request(&request).is_err());
    Ok(())
}

#[test]
fn preparation_coverage_checks_selectors_and_query_ledger() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        InputEvidenceLoadRequest, InputWindowRequest,
    };
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let mut original = resident(true).with_budget(ledger.clone())?;
    original.query = Some(Arc::new(InputQueryCoverage::from_canonical_scan(
        &Default::default(),
        0,
        Default::default(),
    )?));
    let mut request = InputEvidenceLoadRequest {
        query: Some(InputQueryRead {
            selection: Default::default(),
            ledger: ledger.clone(),
        }),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 1,
        }],
        mandatory_roots: Default::default(),
        record_limit: 8,
        byte_limit: 4096,
    };
    assert!(original.preparation_request_is_covered(&request)?);
    request
        .mandatory_roots
        .insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, "missing"));
    assert!(!original.preparation_request_is_covered(&request)?);
    request.mandatory_roots.clear();
    request.windows[0].limit = 3;
    assert!(!original.preparation_request_is_covered(&request)?);
    request.windows[0].limit = 1;
    request.windows.push(request.windows[0].clone());
    assert!(original.preparation_request_is_covered(&request).is_err());
    request.windows.pop();
    request
        .selected_completion_brief_ids
        .insert("unknown".into());
    assert!(!original.preparation_request_is_covered(&request)?);
    request.selected_completion_brief_ids.clear();
    request.interrupted_sources.insert("unobserved".into());
    assert!(!original.preparation_request_is_covered(&request)?);
    original.domain.coverage_mut().execution.sources.insert(
        "unobserved".into(),
        ExecutionSourceCoverage {
            source_message_id: "unobserved".into(),
            revision: 1,
            allocation_highwater: 0,
            attempts: BTreeMap::new(),
        },
    );
    assert!(original.preparation_request_is_covered(&request)?);
    let observed = original
        .domain
        .coverage_mut()
        .execution
        .sources
        .get_mut("unobserved")
        .unwrap();
    observed.allocation_highwater = 1;
    observed.attempts.insert(
        "interrupted-body-not-loaded".into(),
        SourceAttemptObservation {
            attempt_id: "interrupted-body-not-loaded".into(),
            allocation_ordinal: 1,
            admitted_at: Utc::now().to_rfc3339(),
            state: ExecutionAttemptState::Interrupted,
            turn_id_hint: None,
            terminal_outcome_id: None,
            pruned: false,
        },
    );
    assert!(!original.preparation_request_is_covered(&request)?);
    request.interrupted_sources.clear();
    let foreign = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    request.query.as_mut().unwrap().ledger = foreign;
    assert!(original.preparation_request_is_covered(&request).is_err());
    Ok(())
}

#[test]
fn preparation_coverage_drops_only_independently_strict_completion_heads() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        InputEvidenceLoadRequest, InputWindowRequest,
    };
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let head = completion_head();
    let mut original = resident(true).with_budget(ledger)?;
    original
        .domain
        .records_mut()
        .insert(head.locator.key.clone(), head.clone());
    original
        .domain
        .coverage_mut()
        .selected_completion_brief_ids
        .insert(head.locator.key.id.clone());
    original
        .domain
        .coverage_mut()
        .windows
        .push(InputWindowCoverage {
            selector: InputWindowSelector::RecentBriefs,
            limit: 1,
            keys: vec![head.locator.key.clone()],
            is_exhaustive: true,
        });
    original.trim_and_validate()?;
    let mut request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 1,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentBriefs,
                limit: 1,
            },
        ],
        mandatory_roots: Default::default(),
        record_limit: 8,
        byte_limit: 4096,
    };
    assert!(original.preparation_request_is_covered(&request)?);
    let captured = original.capture_for_request(&request)?;
    assert!(captured
        .records
        .iter()
        .any(|record| Arc::ptr_eq(record, &head)));
    request
        .selected_completion_brief_ids
        .insert("unknown".into());
    assert!(!original.preparation_request_is_covered(&request)?);
    request.selected_completion_brief_ids.clear();

    // The other independent strict-root family is equally sufficient.
    original.domain.coverage_mut().windows.pop();
    original
        .domain
        .coverage_mut()
        .mandatory_roots
        .insert(head.locator.key.clone());
    request.windows.pop();
    request.mandatory_roots.insert(head.locator.key.clone());
    original.trim_and_validate()?;
    assert!(original.preparation_request_is_covered(&request)?);

    // An equal ID in another evidence family is not a Brief owning path.
    original.domain.coverage_mut().mandatory_roots.clear();
    request.mandatory_roots.clear();
    let same_id_turn = turn(&head.locator.key.id, 3);
    original
        .domain
        .records_mut()
        .insert(same_id_turn.locator.key.clone(), same_id_turn.clone());
    original.domain.coverage_mut().windows[0]
        .keys
        .insert(0, same_id_turn.locator.key.clone());
    original.domain.coverage_mut().windows[0].limit = 3;
    original
        .domain
        .coverage_mut()
        .turn_transcript_keys
        .insert(head.locator.key.id.clone(), Default::default());
    original.trim_and_validate()?;
    assert!(!original.preparation_request_is_covered(&request)?);
    Ok(())
}

#[test]
fn preparation_coverage_cannot_drop_a_completion_only_optional_absence() -> Result<()> {
    use super::super::completion_sources::{
        CompletionOptionalAbsence, CompletionOptionalSourceObservation, CompletionSourceEdge,
    };
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let mut head = completion_head().as_ref().clone();
    let missing = InputEvidenceKey::new(InputEvidenceFamily::Transcript, "missing-transcript");
    let PreparedInputEvidence::Brief(brief) = &mut head.record else {
        unreachable!()
    };
    brief.content_source = crate::types::BriefContentSource::TranscriptEntry {
        entry_id: missing.id.clone(),
        relation: crate::types::BriefContentSourceRelation::Finalizes,
    };
    let head = Arc::new(head);
    let mut original = resident(true).with_budget(ledger)?;
    original
        .domain
        .records_mut()
        .insert(head.locator.key.clone(), head.clone());
    original
        .domain
        .coverage_mut()
        .selected_completion_brief_ids
        .insert(head.locator.key.id.clone());
    original
        .domain
        .coverage_mut()
        .completion_source_observations
        .push(CompletionOptionalSourceObservation {
            head: head.locator.clone(),
            source: head.locator.clone(),
            edge: CompletionSourceEdge::BriefTranscript,
            declared_target: missing.clone(),
            availability: CompletionOptionalAbsence::GlobalAbsent,
        });
    original.trim_and_validate()?;
    let mut request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: Vec::new(),
        mandatory_roots: Default::default(),
        record_limit: 8,
        byte_limit: 4096,
    };
    assert!(!original.preparation_request_is_covered(&request)?);
    request.mandatory_roots.insert(head.locator.key.clone());
    assert!(!original.preparation_request_is_covered(&request)?);
    let error = original.capture_for_request(&request).unwrap_err();
    assert_eq!(
        error.downcast_ref::<InputEvidenceReadError>(),
        Some(&InputEvidenceReadError::NeedsPreparation(missing))
    );
    Ok(())
}

#[test]
fn missing_mandatory_descendant_never_becomes_optional_unavailable() {
    let mut parent = turn("parent", 1).as_ref().clone();
    let PreparedInputEvidence::Turn(turn) = &mut parent.record else {
        unreachable!()
    };
    turn.input_message_ids.push("missing-input".into());
    let parent = Arc::new(parent);
    let key = parent.locator.key.clone();
    let missing = InputEvidenceKey::new(InputEvidenceFamily::Message, "missing-input");
    assert!(ValidatedInputEvidenceCut::bootstrap(
        scope(),
        vec![parent],
        InputEvidenceCoverage {
            selected_completion_brief_ids: Default::default(),
            completion_source_observations: Default::default(),
            recovery_source_absences: Default::default(),
            replay_source_absences: Default::default(),
            recovery_lineage_messages: Default::default(),
            execution: ExecutionInputCoverage::default(),
            windows: Vec::new(),
            mandatory_roots: BTreeSet::from([key]),
            turn_transcript_keys: BTreeMap::from([("parent".into(), BTreeSet::new())]),
            message_turn_keys: BTreeMap::new(),
            unavailable: BTreeSet::from([missing]),
            record_limit: 8,
            byte_limit: 4096
        }
    )
    .is_err());
}
