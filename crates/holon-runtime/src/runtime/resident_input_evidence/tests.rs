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
fn resident(exhaustive: bool) -> ResidentInputEvidence {
    let a = turn("a", 1);
    let b = turn("b", 2);
    ResidentInputEvidence::bootstrap(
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
fn window_projection_starts_invalid_and_tracks_selector_limit_and_output_changes() -> Result<()> {
    let original = resident(true);
    assert!(original.window_projection.is_none());
    assert!(original.clone().window_projection.is_none());
    let mut warm = original
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("warm window projection")?;
    let cached = warm.window_projection.clone().unwrap();
    assert_eq!(*cached, original.coverage().windows);
    let unchanged = warm.clone();
    assert!(Arc::ptr_eq(
        &cached,
        unchanged.window_projection.as_ref().unwrap()
    ));

    warm.domain.coverage_mut().windows[0].keys.reverse();
    warm.refresh_window_projection();
    assert_eq!(warm.coverage().windows, *cached);
    assert!(!Arc::ptr_eq(
        &cached,
        warm.window_projection.as_ref().unwrap()
    ));
    let cached = warm.window_projection.clone().unwrap();
    warm.domain.coverage_mut().windows[0].limit = 1;
    warm.refresh_window_projection();
    assert!(!Arc::ptr_eq(
        &cached,
        warm.window_projection.as_ref().unwrap()
    ));
    assert_eq!(
        warm.coverage().windows[0].keys,
        vec![turn("b", 2).locator.key.clone()]
    );
    assert!(!warm.coverage().windows[0].is_exhaustive);
    let cached = warm.window_projection.clone().unwrap();
    warm.domain.coverage_mut().windows[0].selector = InputWindowSelector::RecentTools;
    warm.refresh_window_projection();
    assert!(!Arc::ptr_eq(
        &cached,
        warm.window_projection.as_ref().unwrap()
    ));
    assert!(warm.coverage().windows[0].keys.is_empty());
    assert_eq!(unchanged.coverage().windows, original.coverage().windows);
    Ok(())
}

#[test]
fn window_projection_invalidates_same_key_order_insert_remove_and_actual_trim() -> Result<()> {
    let warm = resident(true)
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("warm window projection")?;
    let cached = warm.window_projection.clone().unwrap();
    let mut replacement = turn("a", 3).as_ref().clone();
    replacement.locator.revision = 2;
    replacement.locator.content_digest = "a-reordered".into();
    let reordered = warm
        .with_committed(
            &CommittedInputEvidenceDelta {
                records: vec![Arc::new(replacement)],
                turn_transcript_keys: BTreeMap::from([("a".into(), BTreeSet::new())]),
                ..Default::default()
            },
            BTreeSet::new(),
        )?
        .context("same-key replacement")?;
    assert!(!Arc::ptr_eq(
        &cached,
        reordered.window_projection.as_ref().unwrap()
    ));
    assert_eq!(
        reordered.coverage().windows[0].keys,
        vec![
            turn("a", 3).locator.key.clone(),
            turn("b", 2).locator.key.clone()
        ]
    );
    let cached = reordered.window_projection.clone().unwrap();
    let removed = reordered
        .with_committed(
            &CommittedInputEvidenceDelta {
                removals: vec![CommittedEvidenceRemoval {
                    scope: scope(),
                    key: turn("b", 2).locator.key.clone(),
                    revision: 2,
                    previous_content_digest: Some("digest-b".into()),
                }],
                ..Default::default()
            },
            BTreeSet::new(),
        )?
        .context("exhaustive window removal")?;
    assert!(!Arc::ptr_eq(
        &cached,
        removed.window_projection.as_ref().unwrap()
    ));
    assert_eq!(
        removed.coverage().windows[0].keys,
        vec![turn("a", 3).locator.key.clone()]
    );

    let grown = warm
        .with_committed(
            &CommittedInputEvidenceDelta {
                records: vec![turn("c", 3)],
                turn_transcript_keys: BTreeMap::from([("c".into(), BTreeSet::new())]),
                ..Default::default()
            },
            BTreeSet::new(),
        )?
        .context("window insertion")?;
    assert_eq!(
        grown.coverage().windows[0].keys,
        vec![
            turn("c", 3).locator.key.clone(),
            turn("b", 2).locator.key.clone()
        ]
    );
    assert!(!grown
        .domain
        .records()
        .contains_key(&turn("a", 1).locator.key));
    assert!(
        grown.window_projection.is_none(),
        "actual trim invalidates the new projection"
    );
    let rebuilt = grown
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("rebuild after trim")?;
    let cached = rebuilt.window_projection.clone().unwrap();
    let hit = rebuilt
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("unchanged dependencies")?;
    assert!(Arc::ptr_eq(
        &cached,
        hit.window_projection.as_ref().unwrap()
    ));
    assert_eq!(hit.coverage().windows, grown.coverage().windows);
    Ok(())
}

#[test]
fn window_projection_recall_insert_and_actual_trim_invalidate_without_replacement() -> Result<()> {
    let mut warm = resident(true)
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("warm window projection")?;
    let cached = warm.window_projection.clone().unwrap();
    let a = warm.domain.records()[&InputEvidenceKey::new(InputEvidenceFamily::Turn, "a")].clone();
    warm.merge_output_recall_records(BTreeMap::from([(a.locator.key.clone(), a)]))?;
    assert!(Arc::ptr_eq(
        &cached,
        warm.window_projection.as_ref().unwrap()
    ));
    let changed = turn("a", 4);
    assert!(warm
        .merge_output_recall_records(BTreeMap::from([(changed.locator.key.clone(), changed)]))
        .unwrap_err()
        .to_string()
        .contains("cannot replace another published Input version"));
    assert!(Arc::ptr_eq(
        &cached,
        warm.window_projection.as_ref().unwrap()
    ));

    let recalled = turn("recalled", 0);
    let key = recalled.locator.key.clone();
    warm.merge_output_recall_records(BTreeMap::from([(key.clone(), recalled)]))?;
    assert!(warm.window_projection.is_none());
    warm.domain
        .coverage_mut()
        .turn_transcript_keys
        .insert("recalled".into(), BTreeSet::new());
    warm.output_recall_roots.insert(key.clone());
    warm.refresh_window_projection();
    let cached = warm.window_projection.clone().unwrap();
    warm.trim_and_validate()?;
    assert!(warm.domain.records().contains_key(&key));
    assert!(Arc::ptr_eq(
        &cached,
        warm.window_projection.as_ref().unwrap()
    ));
    warm.output_recall_roots.clear();
    warm.trim_and_validate()?;
    assert!(!warm.domain.records().contains_key(&key));
    assert!(warm.window_projection.is_none());
    assert_eq!(warm.coverage().windows, *cached);
    Ok(())
}

#[test]
fn window_projection_hit_does_not_skip_closure_policy_or_truncated_removal_rejection() -> Result<()>
{
    let warm = resident(true)
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("warm window projection")?;
    let mut corrupt = warm.clone();
    corrupt
        .domain
        .coverage_mut()
        .turn_transcript_keys
        .remove("a");
    let without_turn_coverage = corrupt
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("global Turn window does not require per-Turn transcripts")?;
    assert!(matches!(
        without_turn_coverage
            .capture()?
            .transcripts_for_turns(&["a".into()]),
        Err(InputEvidenceReadError::NeedsPreparation(_)),
    ));
    let mut scoped = without_turn_coverage;
    scoped.domain.coverage_mut().windows[0].selector = InputWindowSelector::OwnerTurns {
        owner: TurnOwner::AgentLifecycle {
            agent_id: scope().agent_id,
        },
    };
    assert!(scoped.trim_and_validate().is_err());
    let mut policy = warm;
    policy.domain.coverage_mut().windows[0].limit = LEGACY_INPUT_WINDOW + 2;
    assert!(policy
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .is_none());

    let partial = resident(false)
        .with_committed(&CommittedInputEvidenceDelta::default(), BTreeSet::new())?
        .context("warm partial projection")?;
    assert!(partial.window_projection.is_some());
    assert!(partial
        .with_committed(
            &CommittedInputEvidenceDelta {
                removals: vec![CommittedEvidenceRemoval {
                    scope: scope(),
                    key: turn("a", 1).locator.key.clone(),
                    revision: 2,
                    previous_content_digest: Some("digest-a".into()),
                }],
                ..Default::default()
            },
            BTreeSet::new(),
        )?
        .is_none());
    Ok(())
}

#[test]
fn window_projection_real_zero_body_query_advances_hit_without_bypassing_original_fences(
) -> Result<()> {
    use crate::runtime_db::{
        input_evidence_snapshot::prepare_complete_query_for_fixture,
        prepared_input_evidence::PreparedInputEvidence as PreparedDbEvidence,
        task_snapshot::TaskDomainLoadRequest,
        transitions::{
            AgentPostureTransitionCommand, AgentStateMutation, InputMutationExecution,
            PreparedInputTransition,
        },
        work_snapshot::WorkDomainLoadRequest,
        RuntimeDb,
    };
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState,
        AgentVisibility, TranscriptEntryKind,
    };

    let directory = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )?;
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        &scope().agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(&scope().agent_id))?;
    let at: DateTime<Utc> = "2026-10-13T00:00:00.123456789Z".parse()?;
    for (id, index) in [("a", 1), ("b", 2)] {
        let prepared = PreparedDbEvidence::turn(
            scope(),
            format!("window-seed-{id}"),
            at,
            TurnRecord::new(&scope().agent_id, id, index),
        )?;
        assert!(matches!(
            db.evidence().commit_prepared_input_evidence(&prepared)?,
            InputMutationExecution::Committed { .. }
        ));
    }
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let (mut owner, request) = prepare_complete_query_for_fixture(&db, &scope(), &ledger)?;
    owner.domain.coverage_mut().windows = resident(true).coverage().windows.clone();
    owner.trim_and_validate()?;
    assert!(owner.window_projection.is_none());
    let windows = owner.coverage().windows.clone();
    let query = owner.query_coverage()?.clone();
    let work_request = WorkDomainLoadRequest {
        capture: super::super::resident_work::WorkCaptureRequest::current(),
        record_limit: 65_536,
        byte_limit: 64 * 1024 * 1024,
    };
    let task_request = TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: super::super::resident_task::TaskCaptureRequest::current(),
        record_limit: work_request.record_limit,
        byte_limit: work_request.byte_limit,
    };
    let commit = |owner: &ResidentInputEvidence, nonce: &str| -> Result<_> {
        let state = db
            .agent_states()
            .latest(&scope().agent_id)?
            .context("State")?;
        let prepared = PreparedInputTransition::posture(
            scope(),
            nonce.into(),
            at,
            AgentPostureTransitionCommand {
                agent_id: scope().agent_id,
                expected_incarnation: Some(1),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(state.clone())),
                    record: Box::new(state),
                },
                audit_events: Vec::new(),
                fault: None,
            },
            None,
        )?;
        let source = owner
            .original_query_source()?
            .context("original query source")?;
        let InputMutationExecution::Committed { value, receipt } = db
            .transitions_in_scope(&scope())
            .commit_prepared_transition_with_input_query(
                &prepared,
                &work_request,
                &ledger,
                &task_request,
                Some(&source),
                None,
            )?
        else {
            anyhow::bail!("new no-op nonce must commit its original query advance");
        };
        assert!(!value.applied);
        assert!(!receipt.outcome.applied);
        let delta = value.effects.input_evidence_delta;
        assert!(delta.records.is_empty(), "actual writer has zero body ACKs");
        assert!(delta.query_advance.is_some());
        assert!(!delta.is_empty(), "a query advance is not an empty delta");
        Ok(delta)
    };
    for index in 0..3 {
        let delta = commit(&owner, &format!("window-zero-body-{index}"))?;
        let next = owner
            .with_committed(&delta, BTreeSet::new())?
            .context("actual zero-body query publication")?;
        if let Some(cached) = &owner.window_projection {
            assert!(Arc::ptr_eq(
                cached,
                next.window_projection.as_ref().unwrap()
            ));
        } else {
            assert!(next.window_projection.is_some());
        }
        assert_eq!(next.coverage().windows, windows);
        assert_eq!(next.capture()?.windows, windows);
        assert_eq!(next.query_coverage()?, &query);
        for (key, record) in owner.domain.records() {
            assert!(Arc::ptr_eq(record, &next.domain.records()[key]));
        }
        assert!(next.capture_for_request(&request)?.windows.is_empty());
        owner = next;
    }
    let delta = commit(&owner, "window-original-fences")?;
    let mut other_scope = owner.clone();
    other_scope.domain.scope_mut().identity_incarnation += 1;
    assert!(other_scope
        .with_committed(&delta, BTreeSet::new())
        .unwrap_err()
        .to_string()
        .contains("another scope"));
    let mut equal_base = owner.clone();
    equal_base.query = owner.query.as_deref().cloned().map(Arc::new);
    assert!(equal_base
        .with_committed(&delta, BTreeSet::new())
        .unwrap_err()
        .to_string()
        .contains("original accepted baseline"));

    let source = owner
        .original_query_source()?
        .context("body writer source")?;
    let transcript = TranscriptEntry::new(
        &scope().agent_id,
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"body":"must remain qualified"}),
    );
    let prepared =
        PreparedDbEvidence::transcript(scope(), "window-missing-body".into(), at, transcript)?;
    let InputMutationExecution::Committed { value, .. } = db
        .evidence()
        .commit_prepared_input_evidence_with_task_budget(
            &prepared,
            &work_request,
            &task_request,
            &ledger,
            Some(&source),
            None,
        )?
    else {
        anyhow::bail!("body writer must commit");
    };
    let mut missing_body = value.input_delta;
    assert!(!missing_body.records.is_empty());
    missing_body.records.clear();
    assert!(owner
        .with_committed(&missing_body, BTreeSet::new())
        .unwrap_err()
        .to_string()
        .contains("exact actual D3 record"));

    let installed = owner
        .with_committed(&delta, BTreeSet::new())?
        .context("valid original publication still installs")?;
    assert!(Arc::ptr_eq(
        owner.window_projection.as_ref().unwrap(),
        installed.window_projection.as_ref().unwrap()
    ));
    Ok(())
}

#[test]
fn validated_selection_preserves_capture_trim_and_corruption_rejection() -> Result<()> {
    let mut original = resident(true);
    let selected = original.required_keys()?;
    assert_eq!(*original.validated_required_keys()?, selected);
    let empty = CommittedInputEvidenceDelta::default();
    assert!(original.can_retain_after(&empty, original.mandatory_roots()));
    let changed_roots = BTreeSet::from([turn("new-root", 3).locator.key.clone()]);
    assert!(!original.can_retain_after(&empty, &changed_roots));
    for delta in [
        CommittedInputEvidenceDelta {
            records: vec![turn("new-record", 3)],
            ..Default::default()
        },
        CommittedInputEvidenceDelta {
            turn_transcript_keys: BTreeMap::from([("a".into(), BTreeSet::new())]),
            ..Default::default()
        },
        CommittedInputEvidenceDelta {
            message_turn_keys: BTreeMap::from([("message".into(), None)]),
            ..Default::default()
        },
        CommittedInputEvidenceDelta {
            execution: ExecutionInputDelta {
                initialized: Some(false),
                ..Default::default()
            },
            ..Default::default()
        },
        CommittedInputEvidenceDelta {
            execution: ExecutionInputDelta {
                open_attempts: BTreeMap::from([("attempt".into(), false)]),
                ..Default::default()
            },
            ..Default::default()
        },
    ] {
        assert!(!original.can_retain_after(&delta, original.mandatory_roots()));
    }
    let mut uncached = original.clone();
    uncached.validated_keys = None;
    assert!(!uncached.can_retain_after(&empty, uncached.mandatory_roots()));
    assert_eq!(*uncached.validated_required_keys()?, selected);
    let extra = turn("unselected", 3);
    let extra_key = extra.locator.key.clone();
    original
        .domain
        .records_mut()
        .insert(extra_key.clone(), extra);
    original.trim_and_validate()?;
    assert!(!original.domain.records().contains_key(&extra_key));
    assert_eq!(*original.validated_required_keys()?, selected);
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
    assert!(original
        .nonterminal_execution_roots_after(&CommittedInputEvidenceDelta::default())
        .is_err());
    Ok(())
}
#[test]
fn validated_publication_shares_keys_until_candidate_changes() -> Result<()> {
    let original = resident(true);
    let selected = original.validated_required_keys()?;
    assert!(Arc::ptr_eq(&selected, &original.validated_required_keys()?));

    let next = original
        .with_committed(
            &CommittedInputEvidenceDelta::default(),
            BTreeSet::from([InputEvidenceKey::new(InputEvidenceFamily::Turn, "a")]),
        )?
        .context("changed mandatory roots must publish a fresh validated candidate")?;
    assert_eq!(*next.validated_required_keys()?, *selected);
    assert!(!Arc::ptr_eq(&selected, &next.validated_required_keys()?));
    assert!(Arc::ptr_eq(&selected, &original.validated_required_keys()?));

    let mut invalid = next.clone();
    invalid
        .domain
        .records_mut()
        .remove(&InputEvidenceKey::new(InputEvidenceFamily::Turn, "a"));
    assert!(invalid.trim_and_validate().is_err());
    assert!(invalid.validated_keys.is_none());
    Ok(())
}
#[test]
fn nonterminal_roots_apply_last_record_and_family_scoped_removals() -> Result<()> {
    use crate::domain::execution_protocol::{
        AdmittedFences, ExecutionBinding, ExecutionOrigin, ExecutionPriority, ExecutionProvenance,
        ExecutionSource, ExecutionSourceIdentity, ExecutionTrust, WorkItemExecutionRecord,
        WorkItemExecutionState,
    };

    fn evidence(
        id: &str,
        family: InputEvidenceFamily,
        terminal: bool,
    ) -> Arc<QualifiedInputEvidence> {
        let mut qualified = turn(id, 1).as_ref().clone();
        qualified.record = match family {
            InputEvidenceFamily::Attempt => PreparedInputEvidence::Attempt(ExecutionAttempt {
                input_projection: None,
                attempt_id: id.into(),
                agent_id: "agent-a".into(),
                source_message_id: None,
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::RuntimeRecovery {
                        recovery_id: id.into(),
                    },
                    generation: 1,
                },
                binding: ExecutionBinding::AgentLifecycle {
                    agent_id: "agent-a".into(),
                },
                provenance: ExecutionProvenance {
                    origin: ExecutionOrigin::RuntimeRecovery,
                    trust: ExecutionTrust::RuntimeInstruction,
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: 1,
                    work_item_source_revision: None,
                    work_item_generation: None,
                    rejoin: None,
                    agent_control_revision: 1,
                    host_registry_revision: 1,
                },
                state: if terminal {
                    ExecutionAttemptState::Settled
                } else {
                    ExecutionAttemptState::Interrupted
                },
                run_id: None,
                turn_id: None,
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: "2026-10-12T00:00:00Z".into(),
                terminal_at: Some("2026-10-12T00:00:01Z".into()),
            }),
            InputEvidenceFamily::WorkExecution => PreparedInputEvidence::WorkExecution {
                work_item_id: id.into(),
                record: WorkItemExecutionRecord {
                    source_revision: 1,
                    state: if terminal {
                        WorkItemExecutionState::Terminal {
                            generation: 1,
                            completion: "done".into(),
                        }
                    } else {
                        WorkItemExecutionState::Runnable {
                            generation: 1,
                            recovery_ref: None,
                        }
                    },
                },
            },
            _ => unreachable!(),
        };
        qualified.locator.key = qualified.record.key();
        qualified.attempt_turn_keys = Some(Default::default());
        Arc::new(qualified)
    }

    for family in [
        InputEvidenceFamily::Attempt,
        InputEvidenceFamily::WorkExecution,
    ] {
        let mut original = resident(true);
        original.validated_keys = None;
        original.domain.coverage_mut().record_limit = 16;
        for id in [
            "live",
            "removed",
            "untouched",
            "terminal",
            "both",
            "unselected",
        ] {
            let record = evidence(id, family, id == "terminal");
            let key = record.locator.key.clone();
            original.domain.records_mut().insert(key.clone(), record);
            if id != "unselected" {
                original.domain.coverage_mut().mandatory_roots.insert(key);
            }
        }
        let key = |id| InputEvidenceKey::new(family, id);
        assert_eq!(
            original.nonterminal_execution_roots_after(&Default::default())?,
            ["live", "removed", "untouched", "both"]
                .into_iter()
                .map(key)
                .collect()
        );
        let delta = CommittedInputEvidenceDelta {
            records: vec![
                evidence("live", family, true),
                evidence("revived", family, true),
                evidence("revived", family, false),
                evidence("terminal", family, false),
                evidence("new-terminal", family, false),
                evidence("new-terminal", family, true),
                evidence("both", family, false),
                // Another family with the same ID cannot replace a root.
                turn("terminal", 3),
            ],
            removals: [
                key("removed"),
                key("both"),
                InputEvidenceKey::new(InputEvidenceFamily::Turn, "untouched"),
            ]
            .into_iter()
            .map(|key| CommittedEvidenceRemoval {
                scope: scope(),
                key,
                revision: 2,
                previous_content_digest: None,
            })
            .collect(),
            ..Default::default()
        };
        assert_eq!(
            original.nonterminal_execution_roots_after(&delta)?,
            ["revived", "terminal", "untouched", "both"]
                .into_iter()
                .map(key)
                .collect()
        );
        original
            .domain
            .records_mut()
            .remove(&InputEvidenceKey::new(InputEvidenceFamily::Turn, "a"));
        assert!(original.nonterminal_execution_roots_after(&delta).is_err());
    }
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
    let mut resident = ResidentInputEvidence::bootstrap(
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
fn committed_cut_without_removed_selectors_rejects_missing_descendants() -> Result<()> {
    let original = resident(false);
    assert!(original.validated_keys.is_some());
    assert!(original.query.is_none());
    assert!(original.output_recall_roots.is_empty());
    let mut record = turn("c", 3).as_ref().clone();
    let PreparedInputEvidence::Turn(owning) = &mut record.record else {
        unreachable!()
    };
    owning.input_message_ids.push("missing-message".into());
    let key = record.locator.key.clone();
    let delta = CommittedInputEvidenceDelta {
        records: vec![Arc::new(record)],
        turn_transcript_keys: BTreeMap::from([("c".into(), BTreeSet::new())]),
        ..Default::default()
    };
    assert!(original
        .with_committed(&delta, BTreeSet::from([key]))?
        .is_none());
    assert!(original
        .capture()?
        .lookup_borrowed(InputEvidenceFamily::Turn, "b")?
        .is_some());
    Ok(())
}

#[test]
fn rolling_window_shares_unchanged_records_and_capture_does_not_pin_map() {
    let original = Arc::new(resident(false));
    let captured = original.capture().unwrap();
    let old = original
        .domain
        .records()
        .get(&InputEvidenceKey::new(InputEvidenceFamily::Turn, "b"))
        .unwrap()
        .clone();
    let next = original
        .with_committed(
            &CommittedInputEvidenceDelta {
                query_advance: None,
                output_recall_invalidation: None,
                execution: ExecutionInputDelta::default(),
                records: vec![turn("c", 3)],
                removals: Vec::new(),
                replay_source_absences: BTreeMap::new(),
                turn_transcript_keys: BTreeMap::from([("c".into(), BTreeSet::new())]),
                message_turn_keys: BTreeMap::new(),
            },
            BTreeSet::new(),
        )
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(
        &old,
        next.domain.records().get(&old.locator.key).unwrap()
    ));
    assert_eq!(
        next.capture().unwrap().windows[0]
            .keys
            .iter()
            .map(|key| key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["c", "b"]
    );
    let weak = Arc::downgrade(&original);
    drop(original);
    assert!(weak.upgrade().is_none());
    assert_eq!(captured.windows[0].keys[0].id, "b");
}
#[test]
fn removal_must_match_the_immediate_resident_predecessor() {
    let original = resident(true);
    let captured = original.capture().unwrap();
    let key = InputEvidenceKey::new(InputEvidenceFamily::Turn, "b");
    let mut delta = CommittedInputEvidenceDelta {
        removals: vec![CommittedEvidenceRemoval {
            scope: scope(),
            key: key.clone(),
            revision: 2,
            previous_content_digest: Some("another-body".into()),
        }],
        ..Default::default()
    };
    assert!(original
        .with_committed(&delta, BTreeSet::new())
        .unwrap_err()
        .to_string()
        .contains("immediate predecessor"));
    assert!(original.capture().unwrap().lookup(&key).unwrap().is_some());
    delta.removals[0].previous_content_digest = Some("digest-b".into());
    let next = original
        .with_committed(&delta, BTreeSet::new())
        .unwrap()
        .unwrap();
    assert!(!next.domain.records().contains_key(&key));
    assert!(next
        .capture()
        .unwrap()
        .records
        .iter()
        .all(|record| record.locator.key != key));
    assert!(
        captured.lookup(&key).unwrap().is_some(),
        "already captured bytes keep their own version"
    );
    // A resident copy can lag multiple canonical revisions; the current
    // removal is authoritative without claiming a direct digest relation.
    delta.removals[0].revision = 3;
    delta.removals[0].previous_content_digest = Some("intermediate-body".into());
    assert!(!original
        .with_committed(&delta, BTreeSet::new())
        .unwrap()
        .unwrap()
        .domain
        .records()
        .contains_key(&key));
}

#[test]
fn truncated_window_removal_invalidates_instead_of_faking_a_full_tail() {
    let original = resident(false);
    let removal = CommittedEvidenceRemoval {
        scope: scope(),
        key: InputEvidenceKey::new(InputEvidenceFamily::Turn, "b"),
        revision: 2,
        previous_content_digest: Some("digest-b".into()),
    };
    assert!(original
        .with_committed(
            &CommittedInputEvidenceDelta {
                query_advance: None,
                output_recall_invalidation: None,
                execution: ExecutionInputDelta::default(),
                records: Vec::new(),
                removals: vec![removal.clone()],
                replay_source_absences: BTreeMap::new(),
                turn_transcript_keys: BTreeMap::new(),
                message_turn_keys: BTreeMap::new(),
            },
            BTreeSet::new()
        )
        .unwrap()
        .is_none());
    let exhaustive = resident(true);
    let next = exhaustive
        .with_committed(
            &CommittedInputEvidenceDelta {
                query_advance: None,
                output_recall_invalidation: None,
                execution: ExecutionInputDelta::default(),
                records: Vec::new(),
                removals: vec![removal],
                replay_source_absences: BTreeMap::new(),
                turn_transcript_keys: BTreeMap::new(),
                message_turn_keys: BTreeMap::new(),
            },
            BTreeSet::new(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(next.capture().unwrap().windows[0].keys.len(), 1);
}
#[test]
fn exhaustive_window_growth_then_removal_requires_hydration() {
    let original = resident(true);
    let grown = original
        .with_committed(
            &CommittedInputEvidenceDelta {
                query_advance: None,
                output_recall_invalidation: None,
                execution: ExecutionInputDelta::default(),
                records: vec![turn("c", 3)],
                removals: Vec::new(),
                replay_source_absences: BTreeMap::new(),
                turn_transcript_keys: BTreeMap::from([("c".into(), BTreeSet::new())]),
                message_turn_keys: BTreeMap::new(),
            },
            BTreeSet::new(),
        )
        .unwrap()
        .unwrap();
    assert!(!grown.capture().unwrap().windows[0].is_exhaustive);
    assert!(!grown
        .domain
        .records()
        .contains_key(&InputEvidenceKey::new(InputEvidenceFamily::Turn, "a")));
    let pruned = grown
        .with_committed(
            &CommittedInputEvidenceDelta {
                query_advance: None,
                output_recall_invalidation: None,
                execution: ExecutionInputDelta::default(),
                records: Vec::new(),
                removals: vec![CommittedEvidenceRemoval {
                    scope: scope(),
                    key: InputEvidenceKey::new(InputEvidenceFamily::Turn, "b"),
                    revision: 2,
                    previous_content_digest: Some("digest-b".into()),
                }],
                replay_source_absences: BTreeMap::new(),
                turn_transcript_keys: BTreeMap::new(),
                message_turn_keys: BTreeMap::new(),
            },
            BTreeSet::new(),
        )
        .unwrap();
    assert!(pruned.is_none());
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
    assert!(ResidentInputEvidence::bootstrap(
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
