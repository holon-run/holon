use super::*;
use crate::{
    runtime::{
        resident_input_evidence::{EvidenceLocator, InputEvidenceScope, QualifiedInputEvidence},
        resident_work::{
            QualifiedWorkRecord, WorkAvailability, WorkCompletionRef, WorkHistoryCoverage,
            WORK_NONOPEN_WINDOW,
        },
    },
    types::{
        AgentState, AuthorityClass, BriefContentSource, BriefContentSourceRelation, BriefRecord,
        MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority, TranscriptEntry,
        WorkItemState,
    },
};
use std::{collections::BTreeMap, sync::Arc};

fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: 1,
    }
}
pub(in crate::context::inputs) fn capture(
    records: Vec<CanonicalWorkRecord>,
    live_work_ids: Vec<String>,
    unresolved_wait_ids: Vec<String>,
    latest_results: BTreeMap<String, Option<WorkCompletionRef>>,
) -> CapturedWork {
    let records = records
        .into_iter()
        .map(|record| {
            Arc::new(QualifiedWorkRecord {
                scope: scope(),
                key: record.key(),
                revision: 1,
                content_digest: "a".repeat(64),
                resident_bytes: serde_json::to_vec(&record).unwrap().len(),
                record,
            })
        })
        .collect::<Vec<_>>();
    CapturedWork {
        scope: scope(),
        revision: 1,
        live_complete: true,
        live_work_ids: live_work_ids.into_iter().collect(),
        unresolved_wait_ids: unresolved_wait_ids.into_iter().collect(),
        active_frame_ids: BTreeSet::new(),
        turn_wait_keys: BTreeMap::new(),
        task_wait_keys: BTreeMap::new(),
        trigger_wait_keys: BTreeMap::new(),
        nonopen: WorkHistoryCoverage {
            limit: WORK_NONOPEN_WINDOW,
            keys: Vec::new(),
            is_exhaustive: true,
        },
        latest_results,
        observations: records
            .iter()
            .map(|r| (r.key.clone(), WorkAvailability::Present))
            .collect(),
        records,
        budget: None,
    }
}
fn evidence(record: PreparedInputEvidence) -> Arc<QualifiedInputEvidence> {
    Arc::new(QualifiedInputEvidence {
        locator: EvidenceLocator {
            scope: scope(),
            key: record.key(),
            revision: 1,
            content_digest: "a".repeat(64),
        },
        record,
        attempt_turn_keys: None,
        created_at: "2026-10-13T00:00:00Z".into(),
        order_sequence: None,
        turn_index: None,
        owner: None,
        resident_bytes: 1024,
    })
}
fn inputs(records: Vec<PreparedInputEvidence>) -> CapturedInputEvidence {
    CapturedInputEvidence {
        query: None,
        selected_completion_brief_ids: Default::default(),
        completion_source_observations: Default::default(),
        recovery_source_absences: Default::default(),
        execution: Default::default(),
        budget: None,
        scope: scope(),
        windows: Vec::new(),
        records: records.into_iter().map(evidence).collect(),
        unavailable: BTreeSet::new(),
        turn_transcript_keys: BTreeMap::new(),
        message_turn_keys: Default::default(),
    }
}
fn completion() -> (
    BriefRecord,
    TranscriptEntry,
    MessageEnvelope,
    WorkCompletionRef,
) {
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original completion body".into(),
        },
    );
    let transcript = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::IncomingMessage,
        None,
        Some(message.id.clone()),
        serde_json::json!({"text":"old preview"}),
    );
    let mut brief = BriefRecord::new("default", BriefKind::Result, "Brief fallback", None, None);
    brief.work_item_id = Some("work".into());
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: transcript.id.clone(),
        relation: BriefContentSourceRelation::Finalizes,
    };
    let head = WorkCompletionRef {
        brief_id: brief.id.clone(),
        transcript_entry_id: Some(transcript.id.clone()),
        source_message_id: Some(message.id.clone()),
    };
    (brief, transcript, message, head)
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn completion_reads_selected_bodies_without_any_sql_history_table() {
    let (brief, transcript, message, head) = completion();
    let work = capture(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        BTreeMap::from([("work".into(), Some(head))]),
    );
    let selected = inputs(vec![
        PreparedInputEvidence::Brief(brief.clone()),
        PreparedInputEvidence::Transcript(transcript),
        PreparedInputEvidence::Message(message.clone()),
    ]);
    let state = AgentState::new("default");
    let adapter = super::super::ResidentContextInputs::new(&selected, &work, &state, &[]).unwrap();
    use super::super::ContextInputs;
    let result = adapter
        .latest_completion_brief_for_work_item("work")
        .unwrap()
        .unwrap();
    assert_eq!(result.source_message.unwrap().body, message.body);
    assert!(matches!(result.brief, std::borrow::Cow::Borrowed(_)));
    assert_eq!(*result.brief, brief);
    // Exercise the complete selection/resolution helper, not just the
    // resident leaf. No Result may trigger a legacy SQL fallback.
    let reports = crate::context::latest_completion_report_by_work_item(
        &adapter,
        "default",
        &BTreeSet::from(["work".into()]),
    )
    .unwrap();
    assert_eq!(reports["work"].text, "original completion body");
    assert_eq!(reports["work"].brief_id.as_deref(), Some(brief.id.as_str()));
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn frozen_optional_absence_preserves_fallback_but_missing_selected_body_is_not_absence() {
    let (brief, _, _, mut head) = completion();
    let selected = inputs(vec![PreparedInputEvidence::Brief(brief.clone())]);
    let work = capture(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        BTreeMap::from([("work".into(), Some(head.clone()))]),
    );
    assert!(completion_input(&work, &selected, "work")
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
    head.transcript_entry_id = None;
    head.source_message_id = None;
    let work = capture(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        BTreeMap::from([("work".into(), Some(head))]),
    );
    let result = completion_input(&work, &selected, "work").unwrap().unwrap();
    assert!(result.content_source.is_none());
    assert!(result.source_message.is_none());
    assert_eq!(result.brief.content_source, brief.content_source);
    assert!(completion_input(&work, &selected, "unknown-work")
        .unwrap_err()
        .downcast_ref::<WorkReadError>()
        .is_some());
    let mut pruned = inputs(vec![PreparedInputEvidence::Brief(brief.clone())]);
    pruned.records.clear();
    pruned
        .unavailable
        .insert(InputEvidenceKey::new(InputEvidenceFamily::Brief, &brief.id));
    assert!(completion_input(&work, &pruned, "work").is_err());
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn work_lookup_distinguishes_unprepared_absent_and_foreign_incarnation() {
    let mut work = capture(Vec::new(), Vec::new(), Vec::new(), BTreeMap::new());
    assert!(work_item(&work, "not-prepared")
        .unwrap_err()
        .downcast_ref::<WorkReadError>()
        .is_some());
    work.observations.insert(
        WorkKey::new(WorkFamily::Work, "not-prepared"),
        WorkAvailability::Absent,
    );
    assert!(work_item(&work, "not-prepared").unwrap().is_none());
    let selected = inputs(Vec::new());
    work.scope.identity_incarnation = 2;
    let state = AgentState::new("default");
    assert!(super::super::ResidentContextInputs::new(&selected, &work, &state, &[]).is_err());
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn incomplete_live_wait_coverage_is_never_an_empty_projection() {
    let mut work = capture(Vec::new(), Vec::new(), Vec::new(), BTreeMap::new());
    work.live_complete = false;
    assert!(active_waits(&work)
        .unwrap_err()
        .downcast_ref::<WorkReadError>()
        .is_some());
    let record = WorkItemRecord::new("default", "current", WorkItemState::Open);
    let work = capture(
        vec![CanonicalWorkRecord::Work(record.clone())],
        vec![record.id.clone()],
        Vec::new(),
        BTreeMap::from([(record.id.clone(), None)]),
    );
    assert_eq!(work_item(&work, &record.id).unwrap(), Some(record));
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn completion_heads_follow_the_bounded_display_selector_without_strict_source_roots() {
    let mut records = Vec::new();
    let mut heads = BTreeMap::new();
    for index in 0..20 {
        let mut record = WorkItemRecord::new(
            "default",
            format!("completed {index}"),
            WorkItemState::Completed,
        );
        record.id = format!("work-{index:02}");
        record.updated_at = chrono::DateTime::from_timestamp_millis(1000 + index).unwrap();
        record.created_at = record.updated_at;
        heads.insert(
            record.id.clone(),
            Some(WorkCompletionRef {
                brief_id: format!("brief-{index:02}"),
                transcript_entry_id: Some(format!("transcript-{index:02}")),
                source_message_id: Some(format!("message-{index:02}")),
            }),
        );
        records.push(CanonicalWorkRecord::Work(record));
    }
    let mut work = capture(records, Vec::new(), Vec::new(), heads);
    work.nonopen.keys = work
        .records
        .iter()
        .map(|record| record.key.clone())
        .collect();
    let state = AgentState::new("default");
    let projection: crate::work_item_scheduling::ContextWorkQueue =
        work.work_queue(&state, Vec::new()).unwrap().into();
    let ids = crate::context::completion_work_item_ids(None, &projection).unwrap();
    assert_eq!(ids.len(), 3);
    let heads = selected_completion_brief_ids(&work, &ids).unwrap();
    assert_eq!(heads.len(), 3);
    assert!(!heads.contains("brief-00"));
    assert!(heads.iter().all(|id| id.starts_with("brief-")));
    assert_eq!(
        heads,
        ids.iter()
            .map(|id| work.latest_result(id).unwrap().unwrap().brief_id.clone())
            .collect()
    );
}
