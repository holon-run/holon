use super::*;
use crate::types::{
    BriefContentSource, BriefContentSourceRelation, BriefKind, Priority, WorkItemState,
};

#[test]
fn copied_brief_source_survives_in_snapshot_clone() {
    let dir = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let agent = AgentState::new("default");
    storage.write_agent_for_fixture(&agent).unwrap();
    let source_text = "outside-window-source".repeat(16_384);
    let source = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        None,
        None,
        serde_json::json!({"blocks":[{"type":"text","text":source_text}]}),
    );
    storage.append_transcript_entry(&source).unwrap();
    let mut brief = BriefRecord::new("default", BriefKind::Result, "short fallback", None, None);
    brief.turn_id = Some("turn-brief-source".into());
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: source.id.clone(),
        relation: BriefContentSourceRelation::Finalizes,
    };
    storage.append_brief(&brief).unwrap();
    let mut turn = TurnRecord::new("default", "turn-brief-source", 1);
    turn.produced_brief_ids.push(brief.id.clone());
    storage.append_turn(&turn).unwrap();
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
            text: "continue".into(),
        },
    );
    let config = ContextConfig {
        recent_messages: 1,
        recent_briefs: 1,
        ..Default::default()
    };
    let execution = super::super::tests::execution_snapshot_for(&agent);
    let mut snapshot = capture_context_from_storage(
        &storage,
        &agent,
        &execution,
        &SkillsRuntimeView::default(),
        &message,
        None,
        &config,
        dir.path(),
    )
    .unwrap();
    let data = Arc::get_mut(&mut snapshot.data).unwrap();
    let history = Arc::get_mut(&mut data.history).unwrap();
    assert!(history.observations.brief_text[&brief.id]
        .as_str()
        .contains(&source_text));
    // The resolved holder retains its source even when the transcript
    // record is no longer in the selected history.
    history.transcript.clear();
    let clone = snapshot.clone();
    assert!(Arc::ptr_eq(&snapshot.data, &clone.data));
    drop((snapshot, storage));
    assert_eq!(
        clone.data.history.observations.brief_text[&brief.id].as_str(),
        source_text
    );
}

#[test]
fn captured_work_payload_survives_after_storage_drops() {
    let dir = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let objective = "resident-work-body".repeat(8192);
    let work = WorkItemRecord::new("default", objective.clone(), WorkItemState::Open);
    storage.append_work_item(&work).unwrap();
    let mut agent = AgentState::new("default");
    agent.current_work_item_id = Some(work.id.clone());
    storage.write_agent_for_fixture(&agent).unwrap();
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
            text: "continue".into(),
        },
    );
    let config = ContextConfig::default();
    let execution = super::super::tests::execution_snapshot_for(&agent);
    let snapshot = capture_context_from_storage(
        &storage,
        &agent,
        &execution,
        &SkillsRuntimeView::default(),
        &message,
        None,
        &config,
        dir.path(),
    )
    .unwrap();
    drop(storage);
    assert_eq!(
        snapshot.data.current_work_item.as_ref().unwrap().objective,
        objective
    );
}

#[test]
fn descriptors_keep_current_revision_and_completion_sources_outside_history() {
    let dir = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let work = WorkItemRecord::new("default", "current", WorkItemState::Open);
    let mut completed = WorkItemRecord::new("default", "finished", WorkItemState::Completed);
    let mut result = BriefRecord::new(
        "default",
        BriefKind::Result,
        "cold completion",
        Some("message_completion_source".into()),
        None,
    );
    result.work_item_id = Some(completed.id.clone());
    result.content_source = BriefContentSource::TranscriptEntry {
        entry_id: "transcript_completion_source".into(),
        relation: BriefContentSourceRelation::Finalizes,
    };
    completed.result_brief_id = Some(result.id.clone());
    storage.append_work_item(&completed).unwrap();
    storage.append_brief(&result).unwrap();
    storage.append_work_item(&work).unwrap();
    let mut agent = AgentState::new("default");
    agent.current_work_item_id = Some(work.id.clone());
    storage.write_agent_for_fixture(&agent).unwrap();
    let execution = super::super::tests::execution_snapshot_for(&agent);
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
            text: "continue".into(),
        },
    );
    let config = ContextConfig {
        recent_briefs: 0,
        ..ContextConfig::default()
    };
    let mut snapshot = capture_context_from_storage(
        &storage,
        &agent,
        &execution,
        &SkillsRuntimeView::default(),
        &message,
        None,
        &config,
        dir.path(),
    )
    .unwrap();
    assert!(snapshot.data.history.briefs.is_empty());
    let full =
        build_context_from_snapshot(&snapshot, config.prompt_budget_estimated_tokens).unwrap();
    assert!(full.sections.iter().any(|section| section
        .content
        .contains(&format!("Result ref: brief:{}", result.id))));
    let descriptor = snapshot
        .descriptors()
        .iter()
        .find(|item| item.reference == format!("brief:{}", result.id))
        .unwrap();
    assert_eq!(descriptor.content_source, Some(result.content_source));
    assert_eq!(
        descriptor.source_refs,
        vec!["message:message_completion_source"]
    );
    assert_eq!(descriptor.work_item_id, Some(completed.id));

    // Reproduce sequential reads returning an older queue and newer current record.
    let data = Arc::get_mut(&mut snapshot.data).unwrap();
    assert!(candidate_items(&data.work_queue_projection).any(|item| item.id == work.id));
    let current = data.current_work_item.as_mut().unwrap();
    assert_eq!(current.id, work.id);
    current.revision += 1;
    let revision = current.revision;
    let result = descriptors(data, false);
    let descriptor = result
        .iter()
        .find(|item| item.reference == format!("work_item:{}", work.id))
        .unwrap();
    assert_eq!(descriptor.revision, Some(revision));
    let plan = data
        .resource_views
        .owned_plans_mut()
        .remove(&work.id)
        .unwrap();
    data.current_work_item.as_mut().unwrap().plan_artifact = Some(plan.clone());
    let cold = descriptors(data, false);
    let loaded = descriptors(data, true);
    assert_eq!(
        cold.iter()
            .find(|item| item.reference == format!("work_item:{}", work.id))
            .unwrap()
            .body_digest
            .as_deref(),
        Some(plan.hash.as_str())
    );
    let unobserved = loaded
        .iter()
        .find(|item| item.reference == format!("work_item:{}", work.id))
        .unwrap();
    assert!(unobserved.body_locator.is_none());
    assert!(unobserved.body_digest.is_none());
}
