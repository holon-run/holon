use super::*;
use crate::{
    projection_eval::{HistorySelector, ProjectionOutcome},
    types::{BriefKind, Priority, TurnOwner, WorkItemState},
};

fn operator_message(text: &str) -> MessageEnvelope {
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

fn append_turn_with_owner(
    storage: &AppStorage,
    turn_id: &str,
    turn_index: u64,
    owner: TurnOwner,
    work_item_id: Option<&str>,
    prompt_text: &str,
    reply_text: &str,
) {
    let mut input = operator_message(prompt_text);
    input.turn_id = Some(turn_id.into());
    input.work_item_id = work_item_id.map(str::to_owned);
    storage.append_message(&input).unwrap();

    let mut entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        serde_json::json!({
            "turn_id": turn_id,
            "blocks": [{"type": "text", "text": reply_text}],
        }),
    );
    entry.created_at =
        chrono::DateTime::from_timestamp(i64::try_from(turn_index).unwrap(), 0).unwrap();
    storage.append_transcript_entry(&entry).unwrap();

    let mut brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        reply_text,
        Some(input.id.clone()),
        None,
    );
    brief.turn_id = Some(turn_id.into());
    brief.work_item_id = work_item_id.map(str::to_owned);
    brief.finalizes_assistant_round_id = Some(entry.id.clone());
    storage.append_brief(&brief).unwrap();

    let mut turn = TurnRecord::new("default", turn_id, turn_index);
    turn.created_at = entry.created_at;
    turn.owner = Some(owner);
    turn.current_work_item_id = work_item_id.map(str::to_owned);
    turn.input_message_ids.push(input.id.clone());
    turn.produced_brief_ids.push(brief.id);
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&input));
    storage.append_turn(&turn).unwrap();
}

#[test]
fn single_path_acquisition_covers_no_work_item_empty_fallback_and_creation_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let config = ContextConfig {
        prompt_budget_estimated_tokens: 64_000,
        ..ContextConfig::default()
    };

    // Turn 1: pre-WorkItem agent-level requirements discussion.
    append_turn_with_owner(
        &storage,
        "turn-1-agent-chat",
        1,
        TurnOwner::AgentLifecycle {
            agent_id: "default".into(),
        },
        None,
        "Discuss requirements before creating a WorkItem",
        "Agreed on scope and milestones.",
    );

    // Scenario 1: No current_work_item -> acquires agent_recent directly.
    let agent_no_work = AgentState::new("default");
    storage.write_agent_for_fixture(&agent_no_work).unwrap();
    let current = operator_message("Create a WorkItem for this plan");
    let snap_no_work = capture_context_from_storage(
        &storage,
        &agent_no_work,
        &super::super::tests::execution_snapshot_for(&agent_no_work),
        &SkillsRuntimeView::default(),
        &current,
        None,
        &config,
        dir.path(),
    )
    .unwrap();
    assert_eq!(
        snap_no_work.history_selection().selector,
        HistorySelector::RecentTurns
    );
    assert_eq!(
        snap_no_work.history_selection().fallback_reason,
        Some("no_current_work_item")
    );
    assert_eq!(
        snap_no_work.history_selection().outcome,
        ProjectionOutcome::Fallback
    );
    assert_eq!(
        snap_no_work.history_selection().window_scope,
        "agent_recent"
    );
    let built_no_work =
        build_context_from_snapshot(&snap_no_work, config.prompt_budget_estimated_tokens).unwrap();
    assert!(built_no_work
        .sections
        .iter()
        .all(|section| section.name != "current_work_item_process_trace"));
    let recent_no_work = built_no_work
        .sections
        .iter()
        .find(|section| section.name == "recent_turns")
        .unwrap();
    assert!(recent_no_work
        .content
        .contains("Discuss requirements before creating a WorkItem"));

    // Scenario 2: Active WorkItem with 0 owned turns -> falls back to agent_recent.
    let work = WorkItemRecord::new("default", "Implement feature", WorkItemState::Open);
    storage.append_work_item(&work).unwrap();
    let mut agent_with_work = AgentState::new("default");
    agent_with_work.current_work_item_id = Some(work.id.clone());
    storage.write_agent_for_fixture(&agent_with_work).unwrap();
    let snap_empty_work = capture_context_from_storage(
        &storage,
        &agent_with_work,
        &super::super::tests::execution_snapshot_for(&agent_with_work),
        &SkillsRuntimeView::default(),
        &current,
        None,
        &config,
        dir.path(),
    )
    .unwrap();
    assert_eq!(
        snap_empty_work.history_selection().selector,
        HistorySelector::RecentTurns
    );
    assert_eq!(
        snap_empty_work.history_selection().fallback_reason,
        Some("no_owned_turn_records")
    );
    assert_eq!(snap_empty_work.history_selection().turns_loaded, 1);

    // Turn 2: WorkItem creation turn (only 1 owned turn for `work`).
    append_turn_with_owner(
        &storage,
        "turn-2-create-work",
        2,
        TurnOwner::WorkItem {
            work_item_id: work.id.clone(),
        },
        Some(&work.id),
        "Create WorkItem and start step 1",
        "Created WorkItem and drafted plan.",
    );

    // Scenario 3: Turn 3 continues WorkItem -> 1-turn pre-creation handoff pulls in Turn 1 + Turn 2.
    let turn3_msg = operator_message("Continue with step 2");
    let snap_handoff = capture_context_from_storage(
        &storage,
        &agent_with_work,
        &super::super::tests::execution_snapshot_for(&agent_with_work),
        &SkillsRuntimeView::default(),
        &turn3_msg,
        None,
        &config,
        dir.path(),
    )
    .unwrap();
    assert_eq!(
        snap_handoff.history_selection().selector,
        HistorySelector::WorkItemScoped
    );
    assert_eq!(snap_handoff.history_selection().fallback_reason, None);
    assert_eq!(
        snap_handoff.history_selection().outcome,
        ProjectionOutcome::Projected
    );
    assert_eq!(snap_handoff.history_selection().turns_loaded, 2);
    let built_handoff =
        build_context_from_snapshot(&snap_handoff, config.prompt_budget_estimated_tokens).unwrap();
    assert!(built_handoff
        .sections
        .iter()
        .all(|section| section.name != "current_work_item_process_trace"));
    let recent_handoff = built_handoff
        .sections
        .iter()
        .find(|section| section.name == "recent_turns")
        .unwrap();
    assert!(recent_handoff
        .content
        .contains("Discuss requirements before creating a WorkItem"));
    assert!(recent_handoff
        .content
        .contains("Agreed on scope and milestones."));
    assert!(recent_handoff
        .content
        .contains("Create WorkItem and start step 1"));

    // Turn 3 committed as second owned turn for `work`.
    append_turn_with_owner(
        &storage,
        "turn-3-work-progress",
        3,
        TurnOwner::WorkItem {
            work_item_id: work.id.clone(),
        },
        Some(&work.id),
        "Continue with step 2",
        "Finished step 2.",
    );

    // Scenario 4: Once WorkItem has >= 2 owned turns, Turn 4 keeps only WorkItem turns.
    let turn4_msg = operator_message("Finish step 3");
    let snap_steady = capture_context_from_storage(
        &storage,
        &agent_with_work,
        &super::super::tests::execution_snapshot_for(&agent_with_work),
        &SkillsRuntimeView::default(),
        &turn4_msg,
        None,
        &config,
        dir.path(),
    )
    .unwrap();
    assert_eq!(
        snap_steady.history_selection().selector,
        HistorySelector::WorkItemScoped
    );
    assert_eq!(snap_steady.history_selection().turns_loaded, 2);
    let built_steady =
        build_context_from_snapshot(&snap_steady, config.prompt_budget_estimated_tokens).unwrap();
    let recent_steady = built_steady
        .sections
        .iter()
        .find(|section| section.name == "recent_turns")
        .unwrap();
    assert!(!recent_steady
        .content
        .contains("Discuss requirements before creating a WorkItem"));
    assert!(recent_steady
        .content
        .contains("Create WorkItem and start step 1"));
    assert!(recent_steady.content.contains("Continue with step 2"));
}

#[test]
fn creation_handoff_never_pulls_previous_turn_owned_by_another_work_item() {
    let dir = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let config = ContextConfig {
        prompt_budget_estimated_tokens: 64_000,
        ..ContextConfig::default()
    };

    let other_work = WorkItemRecord::new("default", "Other WorkItem", WorkItemState::Open);
    let current_work = WorkItemRecord::new("default", "Current WorkItem", WorkItemState::Open);
    storage.append_work_item(&other_work).unwrap();
    storage.append_work_item(&current_work).unwrap();

    // Turn 1 belongs to a DIFFERENT WorkItem.
    append_turn_with_owner(
        &storage,
        "turn-1-other-work",
        1,
        TurnOwner::WorkItem {
            work_item_id: other_work.id.clone(),
        },
        Some(&other_work.id),
        "Secret work on unrelated item",
        "Completed unrelated step.",
    );

    // Turn 2 is the first turn of `current_work`.
    append_turn_with_owner(
        &storage,
        "turn-2-current-work",
        2,
        TurnOwner::WorkItem {
            work_item_id: current_work.id.clone(),
        },
        Some(&current_work.id),
        "Start current item",
        "Started current item.",
    );

    let mut agent = AgentState::new("default");
    agent.current_work_item_id = Some(current_work.id.clone());
    storage.write_agent_for_fixture(&agent).unwrap();
    let next_msg = operator_message("Continue current item");
    let snap = capture_context_from_storage(
        &storage,
        &agent,
        &super::super::tests::execution_snapshot_for(&agent),
        &SkillsRuntimeView::default(),
        &next_msg,
        None,
        &config,
        dir.path(),
    )
    .unwrap();

    assert_eq!(
        snap.history_selection().selector,
        HistorySelector::WorkItemScoped
    );
    assert_eq!(snap.history_selection().turns_loaded, 1);
    let built = build_context_from_snapshot(&snap, config.prompt_budget_estimated_tokens).unwrap();
    let recent = built
        .sections
        .iter()
        .find(|section| section.name == "recent_turns")
        .unwrap();
    assert!(recent.content.contains("Start current item"));
    assert!(!recent.content.contains("Secret work on unrelated item"));
}

#[test]
fn handoff_respects_window_limit_one_active_current_turn_and_work_item_tagged_conversation() {
    // Case A: Defense-in-depth check that a Conversation turn carrying a
    // current_work_item_id is rejected, whereas an unbound Conversation turn is allowed.
    let mut conv_with_work = TurnRecord::new("default", "turn-conv-with-work", 1);
    conv_with_work.owner = Some(TurnOwner::Conversation {
        interaction_id: "conv-1".into(),
    });
    conv_with_work.current_work_item_id = Some("work-other".into());
    assert!(!is_pre_work_item_agent_turn(&conv_with_work, "default"));

    let mut unbound_conv = TurnRecord::new("default", "turn-conv-unbound", 1);
    unbound_conv.owner = Some(TurnOwner::Conversation {
        interaction_id: "conv-1".into(),
    });
    assert!(is_pre_work_item_agent_turn(&unbound_conv, "default"));

    let config = ContextConfig {
        recent_messages: 1,
        prompt_budget_estimated_tokens: 64_000,
        ..ContextConfig::default()
    };

    // Case B: Active persisted current turn + recent_messages=1 still finds true agent predecessor.
    let dir_b = tempfile::tempdir().unwrap();
    let storage_b = AppStorage::new_for_test(dir_b.path()).unwrap();
    let work_b = WorkItemRecord::new("default", "Small window work", WorkItemState::Open);
    storage_b.append_work_item(&work_b).unwrap();
    append_turn_with_owner(
        &storage_b,
        "turn-1-pre-discussion",
        1,
        TurnOwner::AgentLifecycle {
            agent_id: "default".into(),
        },
        None,
        "Pre-creation discussion",
        "Agreed on approach.",
    );
    append_turn_with_owner(
        &storage_b,
        "turn-2-first-owned",
        2,
        TurnOwner::WorkItem {
            work_item_id: work_b.id.clone(),
        },
        Some(&work_b.id),
        "Create small window work",
        "Created small window work.",
    );
    // Persist the active in-flight turn (turn_index 3) so GlobalTurns holds 3 rows.
    let active_msg = operator_message("Continue with active turn persisted");
    let mut active_turn = TurnRecord::new("default", "turn-3-active", 3);
    active_turn.owner = Some(TurnOwner::WorkItem {
        work_item_id: work_b.id.clone(),
    });
    active_turn.current_work_item_id = Some(work_b.id.clone());
    active_turn.input_message_ids.push(active_msg.id.clone());
    storage_b.append_turn(&active_turn).unwrap();

    let mut agent_b = AgentState::new("default");
    agent_b.current_work_item_id = Some(work_b.id.clone());
    storage_b.write_agent_for_fixture(&agent_b).unwrap();
    let snap_b = capture_context_from_storage(
        &storage_b,
        &agent_b,
        &super::super::tests::execution_snapshot_for(&agent_b),
        &SkillsRuntimeView::default(),
        &active_msg,
        None,
        &config,
        dir_b.path(),
    )
    .unwrap();
    assert_eq!(snap_b.history_selection().turns_loaded, 2);
    assert_eq!(
        snap_b.data.history.turn_records[0].turn_id,
        "turn-1-pre-discussion"
    );
    assert_eq!(
        snap_b.data.history.turn_records[1].turn_id,
        "turn-2-first-owned"
    );

    // Case C: window_limit == 1 never false-triggers handoff or exceeds window_limit.
    let resident_b = CapturedAgentContext {
        input_evidence: None,
        work: None,
        tasks: None,
        scheduling: None,
        token: crate::runtime::mutation_owner::PublicationToken {
            identity_incarnation: 1,
            owner_epoch: 1,
            generation: 1,
        },
        identity: None,
        state: Arc::new(agent_b.clone()),
        episode_candidate_limit: config.recent_episode_candidates,
        episodes: vec![],
    };
    let durable_limit_one = acquire_durable_context(
        &storage_b,
        &agent_b,
        &super::super::tests::execution_snapshot_for(&agent_b),
        &SkillsRuntimeView::default(),
        &active_msg,
        None,
        &config,
        ContextHistoryPreparation {
            work_item_scoped_window: 1,
            window_source: "env",
        },
        &resident_b,
    )
    .unwrap();
    assert_eq!(durable_limit_one.data.history_selection.window_limit, 1);
    assert_eq!(durable_limit_one.data.history_selection.turns_loaded, 1);
    assert_eq!(
        durable_limit_one.data.history.turn_records[0].turn_id,
        "turn-2-first-owned"
    );
}
