use super::*;

mod context_queue_tests;

fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "resident-work-agent".into(),
        identity_incarnation: 3,
    }
}
fn qualified(id: &str, state: WorkItemState, revision: u64) -> Arc<QualifiedWorkRecord> {
    let mut work = WorkItemRecord::new(&scope().agent_id, id, state);
    work.id = id.into();
    work.created_at = chrono::DateTime::from_timestamp_millis(1_000).unwrap();
    work.updated_at = work.created_at;
    let record = CanonicalWorkRecord::Work(work);
    Arc::new(QualifiedWorkRecord {
        scope: scope(),
        key: record.key(),
        revision,
        content_digest: "a".repeat(64),
        resident_bytes: serde_json::to_vec(&record).unwrap().len(),
        record,
    })
}
#[test]
fn qualified_work_record_rejects_foreign_scope() -> Result<()> {
    let record = qualified("scope-check", WorkItemState::Open, 1);
    record.validate(&scope())?;
    let mut foreign = scope();
    foreign.identity_incarnation += 1;
    assert!(record
        .validate(&foreign)
        .unwrap_err()
        .to_string()
        .contains("scope/key mismatch"));
    Ok(())
}

fn coverage(records: &[Arc<QualifiedWorkRecord>], revision: u64) -> WorkCoverage {
    let mut value = WorkCoverage {
        revision,
        live_complete: true,
        live_work_ids: BTreeSet::new(),
        unresolved_wait_ids: BTreeSet::new(),
        active_frame_ids: BTreeSet::new(),
        turn_wait_keys: BTreeMap::new(),
        task_wait_keys: BTreeMap::new(),
        trigger_wait_keys: BTreeMap::new(),
        mandatory_roots: BTreeSet::new(),
        observations: BTreeMap::new(),
        nonopen: WorkHistoryCoverage {
            limit: WORK_NONOPEN_WINDOW,
            keys: Vec::new(),
            is_exhaustive: true,
        },
        latest_results: BTreeMap::new(),
    };
    let mut history = Vec::new();
    for evidence in records {
        value
            .observations
            .insert(evidence.key.clone(), WorkAvailability::Present);
        match &evidence.record {
            CanonicalWorkRecord::Work(work) => {
                if matches!(work.state, WorkItemState::Open | WorkItemState::Completing) {
                    value.live_work_ids.insert(work.id.clone());
                }
                if work.state != WorkItemState::Open {
                    history.push((
                        std::cmp::Reverse(work.updated_at),
                        std::cmp::Reverse(work.created_at),
                        &work.id,
                        evidence.key.clone(),
                    ));
                }
                value.latest_results.insert(work.id.clone(), None);
            }
            CanonicalWorkRecord::Wait(wait) => {
                if matches!(
                    wait.status,
                    WaitConditionStatus::Active | WaitConditionStatus::Triggered
                ) {
                    value.unresolved_wait_ids.insert(wait.id.clone());
                }
            }
            CanonicalWorkRecord::Frame(frame) => {
                if frame.state == WorkItemContinuationState::Active {
                    value.active_frame_ids.insert(frame.id.clone());
                }
            }
        }
    }
    history.sort();
    value.nonopen.keys = history.into_iter().map(|(_, _, _, key)| key).collect();
    value
}
fn domain(records: Vec<Arc<QualifiedWorkRecord>>, coverage: WorkCoverage) -> ResidentWorkDomain {
    ResidentWorkDomain::bootstrap(scope(), coverage, records, 1_000, 4 * 1024 * 1024).unwrap()
}

#[test]
fn live_work_is_complete_beyond_the_nonopen_history_window() {
    let mut records = (0..129)
        .map(|index| qualified(&format!("open-{index:03}"), WorkItemState::Open, 1))
        .collect::<Vec<_>>();
    records.push(qualified("completing", WorkItemState::Completing, 1));
    records.push(qualified("completed", WorkItemState::Completed, 1));
    let captured = domain(records.clone(), coverage(&records, 1))
        .capture(&WorkCaptureRequest::current())
        .unwrap();
    assert_eq!(captured.live_work_ids.len(), 130);
    assert!(captured.live_work_ids.contains("completing"));
    assert_eq!(captured.nonopen.keys.len(), 2);
    assert_eq!(captured.records.len(), 131);
}

#[test]
fn active_state_work_keeps_completing_outside_the_history_window() -> Result<()> {
    let mut records = (0..=WORK_NONOPEN_WINDOW)
        .map(|index| {
            qualified(
                &format!("completed-{index:03}"),
                WorkItemState::Completed,
                1,
            )
        })
        .collect::<Vec<_>>();
    records.push(qualified("zz-completing", WorkItemState::Completing, 1));
    records.push(qualified("open", WorkItemState::Open, 1));
    let mut prepared = coverage(&records, 1);
    prepared.nonopen.keys.truncate(WORK_NONOPEN_WINDOW);
    prepared.nonopen.is_exhaustive = false;
    let captured = domain(records, prepared).capture(&WorkCaptureRequest::current())?;
    assert_eq!(captured.nonopen.keys.len(), WORK_NONOPEN_WINDOW);
    assert!(!captured
        .nonopen
        .keys
        .iter()
        .any(|key| key.id == "zz-completing"));
    let state = AgentState::new(&scope().agent_id);
    let ranks = captured.active_state_work_ranks(&state, &[])?;
    assert_eq!(ranks.len(), 2);
    assert!(ranks
        .iter()
        .any(|rank| rank.work_item.id == "zz-completing"));
    Ok(())
}

#[test]
fn selected_capture_releases_unselected_allocations_with_the_domain() {
    let first = qualified("first", WorkItemState::Open, 1);
    let second = qualified("second", WorkItemState::Open, 1);
    let first_weak = Arc::downgrade(&first);
    let second_weak = Arc::downgrade(&second);
    let records = vec![first, second];
    let mut prepared = coverage(&records, 1);
    prepared
        .mandatory_roots
        .insert(WorkKey::new(WorkFamily::Work, "first"));
    let resident = domain(records, prepared);
    let captured = resident
        .capture(&WorkCaptureRequest {
            include_live: false,
            nonopen_limit: 0,
            mandatory_roots: BTreeSet::new(),
            latest_result_work_ids: BTreeSet::new(),
            required_turn_ids: BTreeSet::new(),
            required_task_ids: BTreeSet::new(),
            required_trigger_message_ids: BTreeSet::new(),
        })
        .unwrap();
    drop(resident);
    assert!(first_weak.upgrade().is_some());
    assert!(second_weak.upgrade().is_none());
    assert_eq!(captured.records.len(), 1);
    drop(captured);
    assert!(first_weak.upgrade().is_none());
}

#[test]
fn exact_absence_survives_selection_and_is_not_uncaptured_absence() {
    let missing = WorkKey::new(WorkFamily::Work, "observed-missing");
    let mut prepared = coverage(&[], 1);
    prepared.mandatory_roots.insert(missing.clone());
    prepared
        .observations
        .insert(missing.clone(), WorkAvailability::Absent);
    prepared.latest_results.insert(missing.id.clone(), None);
    let captured = domain(vec![], prepared)
        .capture(&WorkCaptureRequest::current())
        .unwrap();
    assert!(captured.lookup(&missing).unwrap().is_none());
    assert!(captured.latest_result(&missing.id).unwrap().is_none());
    let error = captured
        .lookup(&WorkKey::new(WorkFamily::Work, "not-prepared"))
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<WorkReadError>(),
        Some(WorkReadError::NeedsPreparation(_))
    ));
}

#[test]
fn owning_dependency_cannot_be_replaced_with_an_absent_observation() {
    let original = qualified("blocked", WorkItemState::Open, 1);
    let mut record = original.as_ref().clone();
    let CanonicalWorkRecord::Work(work) = &mut record.record else {
        unreachable!()
    };
    work.blocked_by_wait_id = Some("missing-wait".into());
    record.resident_bytes = serde_json::to_vec(&record.record).unwrap().len();
    let records = vec![Arc::new(record)];
    let mut prepared = coverage(&records, 1);
    prepared.observations.insert(
        WorkKey::new(WorkFamily::Wait, "missing-wait"),
        WorkAvailability::Absent,
    );
    let error = ResidentWorkDomain::bootstrap(scope(), prepared, records, 1_000, 4 * 1024 * 1024)
        .unwrap_err();
    assert!(error.to_string().contains("owning dependency"));
}

#[test]
fn committed_delta_keeps_old_capture_and_requires_exact_base_revision() {
    let old = qualified("work", WorkItemState::Open, 1);
    let resident = domain(vec![old.clone()], coverage(&[old], 1));
    let captured = resident.capture(&WorkCaptureRequest::current()).unwrap();
    let new = qualified("work", WorkItemState::Completed, 2);
    let delta = CommittedWorkDelta {
        scope: scope(),
        base_revision: 1,
        revision: 2,
        records: vec![new.clone()],
        removals: BTreeMap::new(),
        coverage: coverage(&[new], 2),
    };
    let next = resident.with_committed(&delta).unwrap();
    assert!(next.coverage().live_work_ids.is_empty());
    assert!(
        matches!(&captured.records[0].record, CanonicalWorkRecord::Work(work) if work.state == WorkItemState::Open)
    );
    assert!(matches!(
        next.with_committed(&delta)
            .unwrap_err()
            .downcast_ref::<WorkReadError>(),
        Some(WorkReadError::RevisionMismatch { .. })
    ));
}

#[test]
fn wait_lifecycle_projection_preserves_active_open_owner_reader_semantics() {
    let open = qualified("work", WorkItemState::Open, 1);
    let at = chrono::DateTime::from_timestamp_millis(1_000).unwrap();
    let mut wait = WaitConditionRecord {
        id: "wait".into(),
        agent_id: scope().agent_id,
        work_item_id: Some("work".into()),
        status: WaitConditionStatus::Active,
        kind: crate::types::WaitConditionKind::Task,
        source: None,
        subject_ref: Some("task".into()),
        waiting_for: "task result".into(),
        wake_sources: vec![crate::types::WakeSource::TaskResult {
            task_id: "task".into(),
        }],
        continuation: None,
        created_at: at,
        updated_at: at,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    };
    let wait_key = WorkKey::new(WorkFamily::Wait, &wait.id);
    let mut resident: Option<ResidentWorkDomain> = None;
    let mut state = AgentState::new(scope().agent_id);
    state.current_work_item_id = Some("work".into());
    for (index, status) in [
        WaitConditionStatus::Active,
        WaitConditionStatus::Triggered,
        WaitConditionStatus::Resolved,
    ]
    .into_iter()
    .enumerate()
    {
        let revision = index as u64 + 1;
        wait.status = status;
        wait.updated_at = at + chrono::Duration::milliseconds(index as i64);
        if index > 0 {
            wait.trigger_message_id = Some("wake".into());
            wait.triggered_at = Some(at + chrono::Duration::milliseconds(1));
        }
        if index == 2 {
            wait.resolved_at = Some(wait.updated_at);
        }
        let record = CanonicalWorkRecord::Wait(wait.clone());
        let qualified_wait = Arc::new(QualifiedWorkRecord {
            scope: scope(),
            key: wait_key.clone(),
            revision,
            content_digest: "a".repeat(64),
            resident_bytes: serde_json::to_vec(&record).unwrap().len(),
            record,
        });
        let records = vec![open.clone(), qualified_wait.clone()];
        let mut final_coverage = coverage(&records, revision);
        final_coverage.mandatory_roots.insert(wait_key.clone());
        resident = Some(match resident {
            None => domain(records, final_coverage),
            Some(previous) => previous
                .with_committed(&CommittedWorkDelta {
                    scope: scope(),
                    base_revision: revision - 1,
                    revision,
                    records: vec![qualified_wait],
                    removals: BTreeMap::new(),
                    coverage: final_coverage,
                })
                .unwrap(),
        });
        let captured = resident
            .as_ref()
            .unwrap()
            .capture(&WorkCaptureRequest::current())
            .unwrap();
        assert!(captured.lookup(&wait_key).unwrap().is_some());
        assert_eq!(captured.unresolved_wait_ids.contains("wait"), index < 2);
        let projected = captured.work_queue(&state, vec![]).unwrap();
        assert_eq!(projected.items[0].has_active_waits, index == 0);
        let CanonicalWorkRecord::Work(work) = &open.record else {
            unreachable!()
        };
        let legacy_waits = crate::storage::filter_context_active_waits(
            (index == 0).then(|| wait.clone()).into_iter().collect(),
            vec![work.clone()],
        );
        let expected = crate::storage::derive_context_work_queue(
            state.current_work_item_id.as_deref(),
            [(work.id.clone(), work.clone())].into_iter().collect(),
            vec![],
            legacy_waits,
            vec![],
        )
        .unwrap();
        assert_eq!(projected.items, expected.items);
    }

    // A still-Active wait on a no-longer-Open owner is resident but does
    // not reappear in the queue projection's active wait list.
    let completing = qualified("work", WorkItemState::Completing, 4);
    wait.status = WaitConditionStatus::Active;
    wait.resolved_at = None;
    wait.trigger_message_id = None;
    wait.triggered_at = None;
    let record = CanonicalWorkRecord::Wait(wait);
    let qualified_wait = Arc::new(QualifiedWorkRecord {
        scope: scope(),
        key: wait_key,
        revision: 4,
        content_digest: "a".repeat(64),
        resident_bytes: serde_json::to_vec(&record).unwrap().len(),
        record,
    });
    let records = vec![completing, qualified_wait];
    let captured = domain(records.clone(), coverage(&records, 4))
        .capture(&WorkCaptureRequest::current())
        .unwrap();
    assert!(captured.unresolved_wait_ids.contains("wait"));
    assert!(!captured.work_queue(&state, vec![]).unwrap().items[0].has_active_waits);
}

#[test]
fn availability_metadata_roundtrips_and_rejects_duplicate_typed_keys() {
    let record = qualified("work", WorkItemState::Open, 1);
    let prepared = coverage(&[record], 1);
    let encoded = serde_json::to_value(&prepared).unwrap();
    assert_eq!(
        serde_json::from_value::<WorkCoverage>(encoded.clone()).unwrap(),
        prepared
    );
    let mut duplicate = encoded;
    let observations = duplicate["observations"].as_array_mut().unwrap();
    observations.push(observations[0].clone());
    assert!(serde_json::from_value::<WorkCoverage>(duplicate).is_err());
}

#[test]
fn current_work_survives_tiny_legacy_size_hints() {
    let record = qualified("work", WorkItemState::Open, 1);
    let domain =
        ResidentWorkDomain::bootstrap(scope(), coverage(&[record.clone()], 1), vec![record], 0, 1)
            .unwrap();
    assert_eq!(domain.domain.records().len(), 1);
}

#[test]
fn bounded_history_is_separate_from_current_and_selected_metadata() {
    let records = (0..129)
        .map(|index| qualified(&format!("closed-{index:03}"), WorkItemState::Completed, 1))
        .collect::<Vec<_>>();
    let outside = Arc::downgrade(&records[128]);
    let mut prepared = coverage(&records, 1);
    prepared.nonopen.keys.truncate(WORK_NONOPEN_WINDOW);
    prepared.nonopen.is_exhaustive = false;
    let resident = domain(records, prepared);
    assert!(outside.upgrade().is_none());
    let captured = resident
        .capture(&WorkCaptureRequest {
            include_live: false,
            nonopen_limit: 1,
            mandatory_roots: BTreeSet::new(),
            latest_result_work_ids: BTreeSet::new(),
            required_turn_ids: BTreeSet::new(),
            required_task_ids: BTreeSet::new(),
            required_trigger_message_ids: BTreeSet::new(),
        })
        .unwrap();
    assert_eq!(captured.records.len(), 1);
    assert_eq!(captured.observations.len(), 1);
    assert_eq!(captured.latest_results.len(), 1);
    assert!(!captured.nonopen.is_exhaustive);
}
