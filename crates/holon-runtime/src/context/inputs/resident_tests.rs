use super::*;
use crate::{
    runtime::resident_input_evidence::{
        EvidenceLocator, InputEvidenceReadError, InputEvidenceScope, InputWindowCoverage,
    },
    types::{
        AuthorityClass, BriefContentSource, BriefContentSourceRelation, BriefKind, MessageBody,
        MessageKind, MessageOrigin, Priority, ToolExecutionRecord, ToolExecutionStatus,
        TranscriptEntryKind,
    },
};
use holon_context::records::CapturedRecords;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

fn empty_work() -> CapturedWork {
    work::tests::capture(Vec::new(), Vec::new(), Vec::new(), BTreeMap::new())
}
fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: 1,
    }
}
fn message(text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
}
fn evidence(record: PreparedInputEvidence) -> Arc<QualifiedInputEvidence> {
    Arc::new(QualifiedInputEvidence {
        attempt_turn_keys: None,
        locator: EvidenceLocator {
            scope: scope(),
            key: record.key(),
            revision: 1,
            content_digest: "fixture-exact-digest".into(),
        },
        record,
        created_at: "2026-10-13T00:00:00Z".into(),
        order_sequence: Some(1),
        turn_index: None,
        owner: None,
        resident_bytes: 1024,
    })
}
fn captured(records: Vec<Arc<QualifiedInputEvidence>>) -> CapturedInputEvidence {
    CapturedInputEvidence {
        query: None,
        selected_completion_brief_ids: Default::default(),
        completion_source_observations: Default::default(),
        recovery_source_absences: Default::default(),
        execution: Default::default(),
        budget: None,
        scope: scope(),
        windows: Vec::new(),
        records,
        unavailable: BTreeSet::new(),
        turn_transcript_keys: BTreeMap::new(),
        message_turn_keys: Default::default(),
    }
}
fn window(selector: InputWindowSelector, keys: Vec<Key>, limit: usize) -> InputWindowCoverage {
    InputWindowCoverage {
        selector,
        keys,
        limit,
        is_exhaustive: true,
    }
}

#[test]
fn resident_history_checks_scope_family_and_prepared_absences_before_filtering() -> Result<()> {
    let entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::Value::Null,
    );
    let key = Key::new(Family::Transcript, &entry.id);
    let original = evidence(PreparedInputEvidence::Transcript(entry));
    let work = empty_work();
    let state = AgentState::new("default");
    for wrong_scope in [false, true] {
        let mut record = original.clone();
        if wrong_scope {
            Arc::make_mut(&mut record)
                .locator
                .scope
                .identity_incarnation += 1;
        } else {
            Arc::make_mut(&mut record).record = PreparedInputEvidence::Message(message("wrong"));
        }
        let mut resident = captured(vec![record]);
        resident.windows.push(window(
            InputWindowSelector::RecentTranscript,
            vec![key.clone()],
            1,
        ));
        resident
            .turn_transcript_keys
            .insert("turn-a".into(), BTreeSet::from([key.clone()]));
        let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
        assert!(inputs
            .history_transcript(1)
            .unwrap_err()
            .to_string()
            .contains(if wrong_scope {
                "scope mismatch"
            } else {
                "family mismatch"
            }));
        assert!(inputs
            .history_transcript_for_turns(&["turn-a".into()])
            .is_err());
    }
    let mut resident = captured(Vec::new());
    resident.unavailable.insert(key.clone());
    resident
        .turn_transcript_keys
        .insert("pruned".into(), BTreeSet::from([key]));
    let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
    assert!(inputs
        .history_transcript_for_turns(&["pruned".into()])?
        .is_empty());
    assert!(inputs.history_transcript(0)?.is_empty());
    assert!(inputs
        .history_transcript(1)
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
    assert!(inputs
        .history_transcript_for_turns(&["unprepared".into()])
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
    Ok(())
}

#[test]
fn cold_history_reads_keep_full_transcript_behavior() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let storage = AppStorage::new_for_test(directory.path())?;
    let entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"turn_id":"turn-a","body":"cold source"}),
    );
    storage.append_transcript_entry(&entry)?;
    let committed = storage
        .transcript_by_id(&entry.id)?
        .expect("the appended transcript exists");
    assert!(committed.transcript_seq.is_some());
    assert_eq!(committed.kind, entry.kind);
    assert_eq!(committed.data, entry.data);
    assert_eq!(storage.history_transcript(1)?, vec![committed]);
    assert_eq!(
        storage.history_transcript_for_turns(&["turn-a".into()])?,
        storage.transcript_for_turns(&["turn-a".into()])?
    );
    Ok(())
}

#[test]
fn resident_message_existence_preserves_absence_preparation_scope_and_family() -> Result<()> {
    let work = empty_work();
    let state = AgentState::new("default");
    let mut resident = captured(Vec::new());
    resident
        .unavailable
        .insert(Key::new(Family::Message, "pruned"));
    let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
    assert!(!inputs.message_exists("pruned")?);
    assert!(matches!(
        inputs.message_exists("unprepared").unwrap_err().downcast_ref(),
        Some(InputEvidenceReadError::NeedsPreparation(key))
            if key == &Key::new(Family::Message, "unprepared")
    ));
    let source = message("source");
    let mut wrong_scope = evidence(PreparedInputEvidence::Message(source.clone()));
    Arc::get_mut(&mut wrong_scope)
        .unwrap()
        .locator
        .scope
        .identity_incarnation += 1;
    let mut wrong_family = evidence(PreparedInputEvidence::Brief(BriefRecord::new(
        "default",
        BriefKind::Result,
        "not a Message",
        None,
        None,
    )));
    Arc::get_mut(&mut wrong_family).unwrap().locator.key = Key::new(Family::Message, &source.id);
    for (record, expected) in [
        (wrong_scope, "scope mismatch"),
        (wrong_family, "family mismatch"),
    ] {
        let resident = captured(vec![record]);
        let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
        assert!(inputs
            .message_exists(&source.id)
            .unwrap_err()
            .to_string()
            .contains(expected));
    }
    Ok(())
}

#[test]
fn resident_history_message_keeps_absence_scope_and_family_fences() -> Result<()> {
    let source = message("history");
    let id = source.id.clone();
    let valid = evidence(PreparedInputEvidence::Message(source));
    let mut wrong_scope = valid.as_ref().clone();
    wrong_scope.locator.scope.identity_incarnation += 1;
    let mut wrong_family = valid.as_ref().clone();
    wrong_family.record = PreparedInputEvidence::Turn(TurnRecord::new("default", "turn", 1));
    let work = empty_work();
    let state = AgentState::new("default");
    for record in [Arc::new(wrong_scope), Arc::new(wrong_family)] {
        let resident = captured(vec![record]);
        let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
        assert!(inputs.history_message_by_id(&id).is_err());
    }
    let mut resident = captured(vec![valid]);
    resident
        .unavailable
        .insert(Key::new(Family::Message, "absent"));
    let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
    assert!(inputs.history_message_by_id("absent")?.is_none());
    assert!(inputs.history_message_by_id("unprepared").is_err());
    Ok(())
}

fn tool() -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: "tool-large-output".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: Some("turn-a".into()),
        tool_name: "ExecCommand".into(),
        created_at: chrono::Utc::now(),
        completed_at: None,
        duration_ms: 1,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"cmd":"printf hello"}),
        output: serde_json::json!({"exit_code":0,"stdout_preview":"x".repeat(10*1024*1024),"stdout_truncated":true}),
        summary: "completed with large output".into(),
        call_binding: None,
        invocation_surface: None,
    }
}

#[test]
fn migrated_reads_need_no_sql_tables_and_keep_both_history_windows() {
    let anchor = message("trusted anchor");
    let turn_a = TurnRecord::new("default", "turn-a", 1);
    let turn_b = TurnRecord::new("default", "turn-b", 2);
    let brief = BriefRecord::new("default", BriefKind::Result, "result", None, None);
    let transcript = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        serde_json::json!({"turn_id":"turn-a","blocks":[]}),
    );
    let projection = project_tool_record(&tool()).unwrap();
    let mut resident = captured(vec![
        evidence(PreparedInputEvidence::Message(anchor.clone())),
        evidence(PreparedInputEvidence::Turn(turn_a.clone())),
        evidence(PreparedInputEvidence::Turn(turn_b.clone())),
        evidence(PreparedInputEvidence::Brief(brief.clone())),
        evidence(PreparedInputEvidence::Transcript(transcript.clone())),
        evidence(PreparedInputEvidence::ToolExecution(projection.clone())),
    ]);
    let owner = TurnOwner::WorkItem {
        work_item_id: "owner-a".into(),
    };
    resident.windows = vec![
        window(
            InputWindowSelector::GlobalTurns,
            vec![
                Key::new(Family::Turn, "turn-b"),
                Key::new(Family::Turn, "turn-a"),
            ],
            2,
        ),
        window(
            InputWindowSelector::OwnerTurns {
                owner: owner.clone(),
            },
            vec![Key::new(Family::Turn, "turn-a")],
            2,
        ),
        window(
            InputWindowSelector::RecentBriefs,
            vec![Key::new(Family::Brief, &brief.id)],
            1,
        ),
        window(
            InputWindowSelector::RecentTools,
            vec![Key::new(Family::ToolExecution, &projection.id)],
            1,
        ),
        window(
            InputWindowSelector::RecentTranscript,
            vec![Key::new(Family::Transcript, &transcript.id)],
            1,
        ),
        window(
            InputWindowSelector::TrustedOperator,
            vec![Key::new(Family::Message, &anchor.id)],
            1,
        ),
    ];
    resident.turn_transcript_keys.insert(
        "turn-a".into(),
        BTreeSet::from([Key::new(Family::Transcript, &transcript.id)]),
    );
    resident
        .turn_transcript_keys
        .insert("turn-b".into(), BTreeSet::new());
    resident
        .unavailable
        .insert(Key::new(Family::Message, "pruned-message"));
    Arc::make_mut(&mut resident.message_turn_keys).insert(anchor.id.clone(), None);
    let work = empty_work();
    let state = AgentState::new("default");
    let inputs = ResidentContextInputs::new(&resident, &work, &state, &[]).unwrap();
    assert_eq!(inputs.assigned_turn_for_message(&anchor.id).unwrap(), None);
    assert_eq!(inputs.anchor_messages().unwrap(), vec![anchor.clone()]);
    assert_eq!(inputs.message_by_id(&anchor.id).unwrap(), Some(anchor));
    assert_eq!(
        inputs.turns(2).unwrap(),
        vec![turn_a.clone(), turn_b.clone()]
    );
    assert_eq!(
        inputs.turns_for_owner(&owner, 2).unwrap(),
        vec![turn_a.clone()]
    );
    assert_eq!(inputs.turn_by_id("turn-b").unwrap(), Some(turn_b));
    assert_eq!(inputs.briefs(1).unwrap(), vec![brief.clone()]);
    assert_eq!(inputs.brief_by_id(&brief.id).unwrap(), Some(brief));
    assert_eq!(inputs.tools(1).unwrap(), vec![projection.clone()]);
    assert_eq!(inputs.tool_by_id(&projection.id).unwrap(), Some(projection));
    assert_eq!(inputs.transcript(1).unwrap(), vec![transcript.clone()]);
    assert_eq!(
        inputs.transcript_by_id(&transcript.id).unwrap(),
        Some(transcript.clone())
    );
    assert_eq!(
        inputs.transcript_for_turns(&["turn-a".into()]).unwrap(),
        vec![transcript]
    );
    assert!(inputs
        .transcript_for_turns(&["turn-b".into()])
        .unwrap()
        .is_empty());
    assert!(inputs
        .execution_protocol_state("default")
        .unwrap()
        .unwrap()
        .attempts
        .is_empty());
    assert!(inputs.execution_protocol_state("other-agent").is_err());
    assert!(inputs.message_by_id("pruned-message").unwrap().is_none());
    assert!(inputs
        .message_by_id("unprepared")
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
    assert!(inputs
        .turns(3)
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
    assert!(inputs
        .transcript_for_turns(&["uncaptured-turn".into()])
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
    assert!(
        inputs.work_item("remaining-domain").is_err(),
        "uncaptured Work requires explicit preparation"
    );
}

#[test]
fn actual_sql_assignment_owns_history_body_even_when_the_message_hint_names_another_turn() {
    let directory = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(directory.path()).unwrap();
    let mut source = message("body owned by the canonical assignment");
    source.turn_id = Some("preallocated-hint-with-no-turn".into());
    storage.append_message(&source).unwrap();
    let mut turn = TurnRecord::new("default", "actual-turn", 1);
    turn.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "default".into(),
    });
    turn.input_message_ids = vec![source.id.clone()];
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&source));
    storage.append_turn(&turn).unwrap();
    let db = storage.runtime_db().unwrap().unwrap();
    let mut connection = db.connection().unwrap();
    let tx = connection.transaction().unwrap();
    let durable = ContextDurableRead::new(&tx, "default");
    let source = durable.message_by_id(&source.id).unwrap().unwrap();
    assert_eq!(
        source.turn_id.as_deref(),
        Some("preallocated-hint-with-no-turn")
    );
    assert_eq!(
        durable
            .assigned_turn_for_message(&source.id)
            .unwrap()
            .as_deref(),
        Some("actual-turn")
    );
    let mut messages = Vec::new();
    crate::context::hydrate_recent_turn_references(
        &durable,
        std::slice::from_ref(&turn),
        &mut messages,
        &mut Vec::new(),
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(messages, vec![source.clone()]);
    let observations = crate::context::snapshot::HistoryObservations::capture_inputs(
        &durable,
        std::slice::from_ref(&turn),
        &[] as &[BriefRecord],
        &messages,
    )
    .unwrap();
    assert!(observations.message_belongs_to_turn(&turn, &source.id));
    assert!(observations.trigger_summary_valid(&turn));
    let mut selected = captured(vec![
        evidence(PreparedInputEvidence::Message(source.clone())),
        evidence(PreparedInputEvidence::Turn(turn.clone())),
    ]);
    Arc::make_mut(&mut selected.message_turn_keys)
        .insert(source.id.clone(), Some(turn.turn_id.clone()));
    let work = empty_work();
    let state = AgentState::new("default");
    let resident = ResidentContextInputs::new(&selected, &work, &state, &[]).unwrap();
    assert_eq!(
        resident
            .assigned_turn_for_message(&source.id)
            .unwrap()
            .as_deref(),
        Some("actual-turn")
    );
    let resident_observations = crate::context::snapshot::HistoryObservations::capture_inputs(
        &resident,
        std::slice::from_ref(&turn),
        &[] as &[BriefRecord],
        &messages,
    )
    .unwrap();
    tx.commit().unwrap();
    // Pure prompt projection consumes only the already-frozen relation.
    use holon_context::history::CapturedHistory;

    let turns = std::slice::from_ref(&turn);
    let evidence = holon_context::assembly::build_recent_turn_projection_evidence(
        CapturedHistory {
            observations: &resident_observations,
            turn_records: CapturedRecords::from_slice(&turns),
            messages: CapturedRecords::new(&messages),
            briefs: CapturedRecords::empty(),
            tools: CapturedRecords::empty(),
            transcript: CapturedRecords::empty(),
        },
        crate::projection_eval::ProjectionOwner::Command,
    );
    assert!(evidence
        .iter()
        .any(|entry| entry.reference == format!("message:{}", source.id)
            && entry.owner
                == crate::projection_eval::ProjectionOwner::AgentLifecycle {
                    agent_id: "default".into()
                }));
    let projected = crate::context::render_turn_records_with_budget_from_snapshot(
        &resident_observations,
        &[turn],
        &messages,
        &[] as &[BriefRecord],
        &[] as &[ToolContextProjection],
        &[] as &[TranscriptEntry],
        &message("next input"),
        None,
        1024,
    )
    .unwrap();
    assert!(projected.contains("body owned by the canonical assignment"));
    assert_eq!(
        messages[0].turn_id.as_deref(),
        Some("preallocated-hint-with-no-turn")
    );
}

#[test]
fn unassigned_hint_is_explicit_none_but_missing_capture_and_foreign_assignment_fail_closed() {
    let directory = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(directory.path()).unwrap();
    let mut source = message("accepted input has not started");
    source.turn_id = Some("hint-turn".into());
    storage.append_message(&source).unwrap();
    let db = storage.runtime_db().unwrap().unwrap();
    let mut connection = db.connection().unwrap();
    let tx = connection.transaction().unwrap();
    let durable = ContextDurableRead::new(&tx, "default");
    assert!(durable
        .assigned_turn_for_message(&source.id)
        .unwrap()
        .is_none());
    let mut selected = captured(vec![evidence(PreparedInputEvidence::Message(
        source.clone(),
    ))]);
    let work = empty_work();
    let state = AgentState::new("default");
    let missing = ResidentContextInputs::new(&selected, &work, &state, &[]).unwrap();
    assert!(missing
        .assigned_turn_for_message(&source.id)
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
    Arc::make_mut(&mut selected.message_turn_keys).insert(source.id.clone(), None);
    let work = empty_work();
    let state = AgentState::new("default");
    let inputs = ResidentContextInputs::new(&selected, &work, &state, &[]).unwrap();
    assert!(inputs
        .assigned_turn_for_message(&source.id)
        .unwrap()
        .is_none());
    let mut hint_turn = TurnRecord::new("default", "hint-turn", 1);
    hint_turn.input_message_ids = vec![source.id.clone()];
    hint_turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&source));
    let mut hydrated = Vec::new();
    crate::context::hydrate_recent_turn_references(
        &inputs,
        std::slice::from_ref(&hint_turn),
        &mut hydrated,
        &mut Vec::new(),
        &mut Vec::new(),
    )
    .unwrap();
    assert!(
        hydrated.is_empty(),
        "the raw hint was used as an assignment"
    );
    tx.commit().unwrap();
    db.connection().unwrap().execute("INSERT INTO conversation_input_assignments
            (message_id,agent_id,turn_id,revision,assigned_at) VALUES(?1,'other-agent','foreign-turn',1,?2)",
            rusqlite::params![source.id, chrono::Utc::now().to_rfc3339()]).unwrap();
    let tx = connection.transaction().unwrap();
    assert!(ContextDurableRead::new(&tx, "default")
        .assigned_turn_for_message(&source.id)
        .is_err());
}

#[test]
fn resident_history_brief_text_preserves_message_precedence() -> Result<()> {
    for (body, expected) in [
        (
            MessageBody::Text {
                text: " \n ".into(),
            },
            "fallback",
        ),
        (
            MessageBody::Json {
                value: serde_json::json!({"selected":"body"}),
            },
            "{\"selected\":\"body\"}",
        ),
    ] {
        let mut source = message("unused");
        source.body = body;
        let transcript = TranscriptEntry::new(
            "default",
            TranscriptEntryKind::IncomingMessage,
            None,
            Some(source.id.clone()),
            serde_json::json!({"blocks":[{"type":"text","text":"stale transcript"}]}),
        );
        let mut brief = BriefRecord::new("default", BriefKind::Result, "fallback", None, None);
        brief.content_source = BriefContentSource::TranscriptEntry {
            entry_id: transcript.id.clone(),
            relation: BriefContentSourceRelation::Finalizes,
        };
        let resident = captured(vec![
            evidence(PreparedInputEvidence::Transcript(transcript)),
            evidence(PreparedInputEvidence::Message(source)),
            evidence(PreparedInputEvidence::Brief(brief.clone())),
        ]);
        let work = empty_work();
        let state = AgentState::new("default");
        let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
        assert_eq!(inputs.history_brief_text(&brief)?.as_str(), expected);
        assert_eq!(inputs.resolved_brief_text(&brief)?, expected);
    }
    Ok(())
}

#[test]
fn resident_brief_text_preserves_recorded_absence_and_scope_errors() -> Result<()> {
    let source = message("unused");
    let transcript = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::IncomingMessage,
        None,
        Some(source.id.clone()),
        serde_json::json!({"body":{"text":"transcript body"}}),
    );
    let mut brief = BriefRecord::new("default", BriefKind::Result, "fallback", None, None);
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: transcript.id.clone(),
        relation: BriefContentSourceRelation::Finalizes,
    };
    let work = empty_work();
    let state = AgentState::new("default");
    for missing_transcript in [false, true] {
        let mut resident = captured(vec![evidence(PreparedInputEvidence::Brief(brief.clone()))]);
        resident
            .unavailable
            .insert(Key::new(Family::Message, &source.id));
        if missing_transcript {
            resident
                .unavailable
                .insert(Key::new(Family::Transcript, &transcript.id));
        } else {
            resident
                .records
                .push(evidence(PreparedInputEvidence::Transcript(
                    transcript.clone(),
                )));
        }
        let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
        assert_eq!(
            inputs.resolved_brief_text(&brief)?,
            if missing_transcript {
                "fallback"
            } else {
                "transcript body"
            }
        );
        assert_eq!(
            inputs.history_brief_text(&brief)?.as_str(),
            if missing_transcript {
                "fallback"
            } else {
                "transcript body"
            }
        );
    }
    let mut wrong_scope = evidence(PreparedInputEvidence::Transcript(transcript));
    Arc::get_mut(&mut wrong_scope)
        .unwrap()
        .locator
        .scope
        .identity_incarnation += 1;
    let resident = captured(vec![wrong_scope]);
    let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
    assert!(inputs
        .resolved_brief_text(&brief)
        .unwrap_err()
        .to_string()
        .contains("scope mismatch"));
    assert!(inputs
        .history_brief_text(&brief)
        .unwrap_err()
        .to_string()
        .contains("scope mismatch"));
    Ok(())
}

#[test]
fn resident_brief_text_preserves_json_blank_and_block_semantics() -> Result<()> {
    let work = empty_work();
    let state = AgentState::new("default");
    for (kind, body, data, expected) in [
        (
            TranscriptEntryKind::IncomingMessage,
            MessageBody::Text {
                text: " \n ".into(),
            },
            serde_json::json!({"body":{"text":"must not replace blank Message"}}),
            "fallback",
        ),
        (
            TranscriptEntryKind::IncomingMessage,
            MessageBody::Json {
                value: serde_json::json!({"x":"é"}),
            },
            serde_json::Value::Null,
            "{\"x\":\"é\"}",
        ),
        (
            TranscriptEntryKind::AssistantRound,
            MessageBody::Text {
                text: "unused".into(),
            },
            serde_json::json!({"blocks":[{"type":"text","text":"first"},
                 {"type":"tool_call","text":"excluded"},{"type":"text","Text":{"text":"second"}}]}),
            "first second",
        ),
    ] {
        let mut source = message("unused");
        source.body = body;
        let transcript = TranscriptEntry::new("default", kind, None, Some(source.id.clone()), data);
        let mut brief = BriefRecord::new("default", BriefKind::Result, "fallback", None, None);
        brief.content_source = BriefContentSource::TranscriptEntry {
            entry_id: transcript.id.clone(),
            relation: BriefContentSourceRelation::Finalizes,
        };
        let resident = captured(vec![
            evidence(PreparedInputEvidence::Transcript(transcript)),
            evidence(PreparedInputEvidence::Message(source)),
        ]);
        let inputs = ResidentContextInputs::new(&resident, &work, &state, &[])?;
        assert_eq!(inputs.resolved_brief_text(&brief)?, expected);
    }
    Ok(())
}

#[test]
fn unprepared_brief_source_cannot_silently_render_fallback_text() {
    let mut brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "fallback must not hide unprepared source",
        None,
        None,
    );
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: "not-prepared".into(),
        relation: BriefContentSourceRelation::Finalizes,
    };
    let resident = captured(vec![evidence(PreparedInputEvidence::Brief(brief.clone()))]);
    let work = empty_work();
    let state = AgentState::new("default");
    let inputs = ResidentContextInputs::new(&resident, &work, &state, &[]).unwrap();
    let error = crate::context::snapshot::HistoryObservations::capture_inputs(
        &inputs,
        &[] as &[TurnRecord],
        &[brief],
        &[] as &[MessageEnvelope],
    )
    .unwrap_err();
    assert!(error.downcast_ref::<InputEvidenceReadError>().is_some());
}

#[test]
fn durable_settlement_aggregate_keeps_exclusions_reply_bound_and_original_body() {
    use crate::{
        runtime_db::task_result_settlement::{upsert_pending_tx, TaskResultSettlementState},
        types::{AdmissionContext, MessageDeliverySurface},
    };
    let directory = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(directory.path()).unwrap();
    let current = message("current input");
    let reply = message("original reply body outside resident history");
    storage.append_message(&current).unwrap();
    storage.append_message(&reply).unwrap();
    let result = |task_id: &str, reply_id: &str| {
        let mut message = MessageEnvelope::new(
            "default",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task_id.into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "task terminal summary".into(),
            },
        );
        message.task_id = Some(task_id.into());
        message.delivery_surface = Some(MessageDeliverySurface::TaskRejoin);
        message.admission_context = Some(AdmissionContext::RuntimeOwned);
        message.metadata = Some(serde_json::json!({"task_id":task_id,
                "task_kind":crate::types::AGENT_MESSAGE_WAIT_TASK_KIND,"task_status":"completed",
                "task_detail":{"reply_content_source":"original_message","message_id":reply_id}}));
        message
    };
    let skip = result("skip-task", &current.id);
    let first = result("first-task", &reply.id);
    let duplicate = result("duplicate-task", &reply.id);
    for message in [&skip, &first, &duplicate] {
        storage.append_message(message).unwrap();
    }
    let db = storage.runtime_db().unwrap().unwrap();
    let mut connection = db.connection().unwrap();
    let tx = connection.transaction().unwrap();
    let at = chrono::Utc::now();
    for (id, message) in [
        ("0-current", &current),
        ("1-skip-reply", &skip),
        ("2-first", &first),
        ("3-duplicate", &duplicate),
    ] {
        let record = TaskResultSettlementRecord {
            result_identity: id.into(),
            agent_id: "default".into(),
            task_id: message
                .task_id
                .clone()
                .unwrap_or_else(|| "current-task".into()),
            message_id: message.id.clone(),
            work_item_id: None,
            rejoin_generation: 1,
            source: crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
                parent_turn_id: "parent-turn".into(),
            },
            task_status: "completed".into(),
            state: TaskResultSettlementState::CallerAdmitted,
            activation_id: Some("activation".into()),
            disposition: None,
            created_at: at,
            updated_at: at,
            admitted_at: Some(at),
            settled_at: None,
            deferred_reason: None,
            deferred_at: None,
            next_recheck_at: None,
            recovery_epoch: 0,
            recovery_attempts: 0,
            last_recovery_root_attempt_id: None,
            last_recovery_admitted_at: None,
            recovery_paused_at: None,
            recovery_diagnostic_at: None,
            source_projection: None,
            reply_projection: None,
        };
        upsert_pending_tx(&tx, &record).unwrap();
    }
    let durable = ContextDurableRead::new(&tx, "default");
    let resident = captured(Vec::new());
    let work = empty_work();
    let state = AgentState::new("default");
    let inputs = ResidentContextInputs::new(&resident, &work, &state, &[]).unwrap();
    assert!(inputs.message_by_id(&reply.id).is_err());
    assert!(inputs
        .admitted_settlement_inputs("default", "activation", &current.id, 1)
        .unwrap_err()
        .downcast_ref::<crate::runtime::resident_task::TaskReadError>()
        .is_some());
    // The legacy adapter remains explicit; resident reads cannot borrow it.
    let pending = durable
        .admitted_settlement_inputs("default", "activation", &current.id, 1)
        .unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].record.message_id, first.id);
    assert_eq!(pending[0].reply.as_ref().unwrap().body, reply.body);
    assert_eq!(pending[1].record.message_id, duplicate.id);
    assert!(
        pending[1].reply.is_none(),
        "reply fetch stays bounded and deduplicated"
    );
}

#[test]
fn resident_task_context_reads_only_selected_roots_after_current_reply_exclusion() {
    let (tasks, messages) = crate::runtime::task_reads::tests::admitted_fixture().unwrap();
    let work = empty_work();
    let mut state = AgentState::new("default");
    state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        activation_id: Some("original-open-activation".into()),
        admission_provenance: None,
        source_message_id: messages[0].id.clone(),
        turn_id: "selector-current-turn".into(),
        owner: None,
        work_item_id: None,
        claimed_work_revision: None,
    });
    for (current, expected_roots, expected_results) in [
        (
            "result-current-task",
            vec![
                "result-first-task",
                "result-duplicate-task",
                "reply-outside-window",
            ],
            vec!["result-first-task", "result-duplicate-task"],
        ),
        (
            "reply-outside-window",
            vec!["result-current-task", "result-skip-task"],
            vec!["result-current-task", "result-skip-task"],
        ),
    ] {
        let roots = pending_task_input_roots(&tasks, &state, current).unwrap();
        assert_eq!(
            roots.roots,
            expected_roots
                .into_iter()
                .map(|id| Key::new(Family::Message, id))
                .collect()
        );
        let selected = captured(
            messages
                .iter()
                .filter(|message| {
                    roots
                        .roots
                        .contains(&Key::new(Family::Message, &message.id))
                })
                .cloned()
                .map(|message| evidence(PreparedInputEvidence::Message(message)))
                .collect(),
        );
        let inputs = ResidentContextInputs::new(&selected, &work, &state, &[])
            .unwrap()
            .with_tasks(&tasks)
            .unwrap();
        let rows = inputs
            .admitted_settlement_inputs("default", "original-open-activation", current, 1)
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row.record.message_id.as_str())
                .collect::<Vec<_>>(),
            expected_results
        );
    }
}

#[test]
fn tool_context_projection_drops_large_stdout_before_capture_and_projection() {
    let record = tool();
    let projection = project_tool_record(&record).unwrap();
    drop(record);
    let bytes = serde_json::to_vec(&projection).unwrap();
    assert!(bytes.len() < 32 * 1024);
    assert!(!String::from_utf8(bytes).unwrap().contains(&"x".repeat(256)));
    assert!(projection.command.truncated);
    assert!(projection.command.has_output_evidence);
    assert_eq!(
        projection.command.command_preview.as_deref(),
        Some("printf hello")
    );
    let rendered =
        holon_context::history::render_recent_tool_execution_rollup(&[&projection]).join("\n");
    assert!(rendered.contains("printf hello"));
    assert!(rendered.contains("tool_execution:tool-large-output:output"));
}

fn isolate_resident_warning_test() -> bool {
    const CHILD_TEST: &str = "HOLON_RESIDENT_REF_WARNING_CHILD_TEST";
    let thread = std::thread::current();
    let test_name = thread.name().expect("named libtest thread");
    if std::env::var(CHILD_TEST).as_deref() == Ok(test_name) {
        return false;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_TEST, test_name)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated {test_name} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    true
}

struct ResidentDiagnosticWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for ResidentDiagnosticWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct EmptyResidentResources;

impl crate::context::snapshot::ContextResources for EmptyResidentResources {
    fn plan(
        &self,
        _: &crate::types::WorkItemRecord,
    ) -> Result<Option<crate::types::WorkItemPlanArtifact>> {
        Ok(None)
    }

    fn notes(&self) -> Option<String> {
        None
    }
}

fn capture_resident_context_build_diagnostics(
    inputs: &ResidentContextInputs<'_>,
    state: &AgentState,
    current_message: &MessageEnvelope,
    config: &crate::context::ContextConfig,
    resident_ctx: &crate::runtime::resident_state::CapturedAgentContext,
) -> (crate::context::BuiltContext, String) {
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer_output = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || ResidentDiagnosticWriter(writer_output.clone()))
        .finish();
    let built = tracing::subscriber::with_default(subscriber, || {
        let execution = crate::context::tests::execution_snapshot_for(state);
        let durable = crate::context::snapshot::acquire_durable_context(
            inputs,
            state,
            &execution,
            &crate::types::SkillsRuntimeView::default(),
            current_message,
            None,
            config,
            crate::context::ContextHistoryPreparation::default(),
            resident_ctx,
        )
        .unwrap();
        let snapshot = crate::context::snapshot::observe_context_resources(
            durable,
            &EmptyResidentResources,
            0,
        )
        .unwrap();
        crate::context::build_context_from_snapshot(
            &snapshot,
            config.prompt_budget_estimated_tokens,
        )
        .unwrap()
    });
    let bytes = output.lock().unwrap().clone();
    (built, String::from_utf8(bytes).unwrap())
}

fn empty_tasks_for_scope(
    scope: InputEvidenceScope,
) -> crate::runtime::resident_task::CapturedTasks {
    crate::runtime::resident_task::CapturedTasks {
        scope,
        revision: 1,
        coverage: crate::runtime::resident_task::TaskCoverage {
            revision: 1,
            stop: Default::default(),
            status: Default::default(),
            query: Default::default(),
            running: Default::default(),
            recovery_sources: BTreeMap::new(),
            recovery_at: None,
            active_complete: true,
            unsettled_complete: true,
            active_task_ids: BTreeSet::new(),
            unsettled_result_ids: BTreeSet::new(),
            task_metadata: BTreeMap::new(),
            result_metadata: BTreeMap::new(),
            result_dependencies: BTreeMap::new(),
            task_result_ids: BTreeMap::new(),
            activation_result_ids: BTreeMap::new(),
            reply_result_ids: BTreeMap::new(),
            required_keys: BTreeSet::new(),
            observations: BTreeMap::new(),
            terminal: crate::runtime::resident_task::TaskHistoryCoverage {
                limit: 0,
                keys: Vec::new(),
                is_exhaustive: true,
            },
        },
        records: Vec::new(),
        stop_records: Vec::new(),
    }
}

fn resident_warning_fixture(
    agent_id: &str,
) -> (
    CapturedInputEvidence,
    CapturedWork,
    crate::runtime::resident_task::CapturedTasks,
    AgentState,
    MessageEnvelope,
    crate::runtime::resident_state::CapturedAgentContext,
) {
    let scope = InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation: 1,
    };
    let make_msg = |id: &str, text: &str, turn_id: Option<&str>| {
        let mut msg = MessageEnvelope::new(
            agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator:test".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: text.to_owned(),
            },
        );
        msg.id = id.to_owned();
        msg.turn_id = turn_id.map(str::to_owned);
        msg
    };
    let foreign_msg = make_msg("msg-foreign", "SECRET_FOREIGN_UNVERIFIABLE_BODY", None);
    let retried_msg = make_msg("msg-retried", "RETRIED_OWNED_BODY", Some("turn-retry"));
    let current_msg = make_msg("msg-current", "current prompt", None);

    let mut foreign_turn = TurnRecord::new(agent_id, "turn-foreign", 1);
    foreign_turn.input_message_ids = vec![foreign_msg.id.clone(), "msg-missing".to_owned()];
    foreign_turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&foreign_msg));

    let mut interrupted_turn = TurnRecord::new(agent_id, "turn-interrupted", 2);
    interrupted_turn.input_message_ids = vec![retried_msg.id.clone()];
    interrupted_turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&retried_msg));
    interrupted_turn.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(
        &crate::types::TurnTerminalRecord {
            turn_id: interrupted_turn.turn_id.clone(),
            turn_index: interrupted_turn.turn_index,
            kind: crate::types::TurnTerminalKind::Interrupted,
            reason: Some("input_evidence_not_prepared".into()),
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: chrono::Utc::now(),
            duration_ms: 0,
        },
    ));

    let mut retry_turn = TurnRecord::new(agent_id, "turn-retry", 3);
    retry_turn.input_message_ids = vec![retried_msg.id.clone()];
    retry_turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&retried_msg));

    let wrap = |record: PreparedInputEvidence| {
        Arc::new(QualifiedInputEvidence {
            attempt_turn_keys: None,
            locator: EvidenceLocator {
                scope: scope.clone(),
                key: record.key(),
                revision: 1,
                content_digest: "fixture-exact-digest".into(),
            },
            record,
            created_at: "2026-10-13T00:00:00Z".into(),
            order_sequence: Some(1),
            turn_index: None,
            owner: None,
            resident_bytes: 1024,
        })
    };
    let mut selected = captured(vec![
        wrap(PreparedInputEvidence::Message(foreign_msg.clone())),
        wrap(PreparedInputEvidence::Message(retried_msg.clone())),
        wrap(PreparedInputEvidence::Message(current_msg.clone())),
        wrap(PreparedInputEvidence::Turn(foreign_turn.clone())),
        wrap(PreparedInputEvidence::Turn(interrupted_turn.clone())),
        wrap(PreparedInputEvidence::Turn(retry_turn.clone())),
    ]);
    selected.scope = scope.clone();
    selected.windows = vec![
        window(
            InputWindowSelector::TrustedOperator,
            vec![Key::new(Family::Message, &current_msg.id)],
            8,
        ),
        window(
            InputWindowSelector::GlobalTurns,
            vec![
                Key::new(Family::Turn, &retry_turn.turn_id),
                Key::new(Family::Turn, &interrupted_turn.turn_id),
                Key::new(Family::Turn, &foreign_turn.turn_id),
            ],
            8,
        ),
        window(InputWindowSelector::RecentTranscript, Vec::new(), 8),
        window(InputWindowSelector::RecentBriefs, Vec::new(), 8),
        window(InputWindowSelector::RecentTools, Vec::new(), 8),
    ];
    selected.unavailable = BTreeSet::from([Key::new(Family::Message, "msg-missing")]);
    selected.message_turn_keys = Arc::new(BTreeMap::from([
        (foreign_msg.id.clone(), None),
        (retried_msg.id.clone(), Some("turn-retry".to_owned())),
        (current_msg.id.clone(), None),
    ]));
    let mut work = empty_work();
    work.scope = scope.clone();
    let tasks = empty_tasks_for_scope(scope);
    let state = AgentState::new(agent_id);
    let resident_ctx = crate::runtime::resident_state::CapturedAgentContext {
        token: crate::runtime::mutation_owner::PublicationToken {
            owner_epoch: 1,
            identity_incarnation: 1,
            generation: 1,
        },
        state: Arc::new(state.clone()),
        identity: None,
        episode_candidate_limit: crate::context::ContextConfig::default().recent_episode_candidates,
        episodes: Vec::new(),
        input_evidence: None,
        work: None,
        tasks: None,
        scheduling: None,
    };
    (selected, work, tasks, state, current_msg, resident_ctx)
}

#[test]
fn resident_context_build_deduplicates_foreign_and_missing_reference_warns_across_rounds() {
    if isolate_resident_warning_test() {
        return;
    }
    let config = crate::context::ContextConfig {
        recent_messages: 4,
        ..crate::context::ContextConfig::default()
    };
    let deduper = crate::context::RecentTurnReferenceWarningDeduper::new();
    let (selected_a, work_a, tasks_a, state_a, current_a, resident_a) =
        resident_warning_fixture("agent-a");
    let inputs_a = ResidentContextInputs::new(&selected_a, &work_a, &state_a, &[])
        .unwrap()
        .with_tasks(&tasks_a)
        .unwrap()
        .with_reference_warning_deduper(&deduper);

    // Round 1 emits WARN once for the unverifiable reference and once for the missing message,
    // never hydrates the foreign message, and never WARNs for the superseded interrupted turn.
    let (built_1, diag_1) = capture_resident_context_build_diagnostics(
        &inputs_a,
        &state_a,
        &current_a,
        &config,
        &resident_a,
    );
    let rendered_1 = built_1
        .sections
        .iter()
        .map(|s| s.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !rendered_1.contains("SECRET_FOREIGN_UNVERIFIABLE_BODY"),
        "foreign/unverifiable message must never hydrate"
    );
    assert!(
        rendered_1.contains("RETRIED_OWNED_BODY"),
        "owning retry turn must still hydrate its message"
    );
    assert_eq!(
        diag_1
            .matches("recent_turns ignored foreign or unverifiable cross-turn message reference")
            .count(),
        1,
        "round 1 diag: {diag_1}"
    );
    assert_eq!(
        diag_1
            .matches("recent_turns turn record references missing message")
            .count(),
        1,
        "round 1 diag: {diag_1}"
    );
    assert!(
        diag_1.contains("recent_turns ignored superseded interrupted-turn message reference"),
        "round 1 diag: {diag_1}"
    );

    // Subsequent build_context rounds in the same resident lifecycle stay fail-closed and emit 0 WARNs.
    for round in 2..=3 {
        let (built_n, diag_n) = capture_resident_context_build_diagnostics(
            &inputs_a,
            &state_a,
            &current_a,
            &config,
            &resident_a,
        );
        let rendered_n = built_n
            .sections
            .iter()
            .map(|s| s.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !rendered_n.contains("SECRET_FOREIGN_UNVERIFIABLE_BODY"),
            "round {round} must remain fail-closed"
        );
        assert!(
            !diag_n.contains("WARN"),
            "round {round} must not repeat WARN: {diag_n}"
        );
    }

    // Different agent_id sharing the deduper still emits its own WARNs once.
    let (selected_b, work_b, tasks_b, state_b, current_b, resident_b) =
        resident_warning_fixture("agent-b");
    let inputs_b = ResidentContextInputs::new(&selected_b, &work_b, &state_b, &[])
        .unwrap()
        .with_tasks(&tasks_b)
        .unwrap()
        .with_reference_warning_deduper(&deduper);
    let (_built_b1, diag_b1) = capture_resident_context_build_diagnostics(
        &inputs_b,
        &state_b,
        &current_b,
        &config,
        &resident_b,
    );
    assert_eq!(
        diag_b1
            .matches("recent_turns ignored foreign or unverifiable cross-turn message reference")
            .count(),
        1,
        "agent-b round 1 diag: {diag_b1}"
    );
    assert_eq!(
        diag_b1
            .matches("recent_turns turn record references missing message")
            .count(),
        1,
        "agent-b round 1 diag: {diag_b1}"
    );
    let (_built_b2, diag_b2) = capture_resident_context_build_diagnostics(
        &inputs_b,
        &state_b,
        &current_b,
        &config,
        &resident_b,
    );
    assert!(
        !diag_b2.contains("WARN"),
        "agent-b round 2 must not repeat WARN: {diag_b2}"
    );

    // A fresh resident lifecycle (new deduper) warns once again.
    let fresh_deduper = crate::context::RecentTurnReferenceWarningDeduper::new();
    let inputs_fresh = ResidentContextInputs::new(&selected_a, &work_a, &state_a, &[])
        .unwrap()
        .with_tasks(&tasks_a)
        .unwrap()
        .with_reference_warning_deduper(&fresh_deduper);
    let (_built_fresh, diag_fresh) = capture_resident_context_build_diagnostics(
        &inputs_fresh,
        &state_a,
        &current_a,
        &config,
        &resident_a,
    );
    assert_eq!(
        diag_fresh
            .matches("recent_turns ignored foreign or unverifiable cross-turn message reference")
            .count(),
        1,
        "fresh resident diag: {diag_fresh}"
    );
    assert_eq!(
        diag_fresh
            .matches("recent_turns turn record references missing message")
            .count(),
        1,
        "fresh resident diag: {diag_fresh}"
    );
}
