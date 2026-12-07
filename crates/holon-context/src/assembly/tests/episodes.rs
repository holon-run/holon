use super::*;
use crate::episodes::build_relevant_episode_memory_section;
use holon_domain::{
    ContextEpisodeRecord, EpisodeBoundaryReason, WorkItemPlanStatus, WorkItemState,
    AGENT_HOME_WORKSPACE_ID,
};

#[test]
fn build_context_selects_only_relevant_archived_episodes_that_fit_budget() {
    let old_episode = ContextEpisodeRecord {
        id: "ep_old".into(),
        agent_id: "default".into(),
        workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
        created_at: chrono::Utc::now(),
        finalized_at: chrono::Utc::now(),
        start_turn_index: 1,
        end_turn_index: 3,
        start_message_count: Some(1),
        end_message_count: Some(6),
        boundary_reason: EpisodeBoundaryReason::HardTurnCap,
        current_work_item_id: Some("work_old".into()),
        objective: Some("Refactor parser".into()),
        work_summary: Some("parser cleanup".into()),
        scope_hints: vec!["keep unrelated runtime behavior unchanged".into()],
        source_turn_ids: vec![],
        source_refs: vec![],
        generated_by: None,
        working_set_files: vec!["src/parser.rs".into()],
        decisions: vec![],
        carry_forward: vec![],
        waiting_on: vec![],
    };

    let relevant_episode = ContextEpisodeRecord {
        id: "ep_relevant".into(),
        agent_id: "default".into(),
        workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
        created_at: chrono::Utc::now(),
        finalized_at: chrono::Utc::now(),
        start_turn_index: 4,
        end_turn_index: 7,
        start_message_count: Some(7),
        end_message_count: Some(14),
        boundary_reason: EpisodeBoundaryReason::WaitBoundary,
        current_work_item_id: Some("work_runtime".into()),
        objective: Some("Fix wake path".into()),
        work_summary: Some("wake path patching".into()),
        scope_hints: vec!["keep behavior unchanged outside the wake path".into()],
        source_turn_ids: vec![
            "turn-stable-4".into(),
            "turn-stable-5".into(),
            "turn-stable-6".into(),
            "turn-stable-7".into(),
        ],
        source_refs: vec!["turn:turn-stable-4".into(), "turn:turn-stable-5".into()],
        generated_by: Some(holon_domain::ContextEpisodeGeneratedBy {
            component: "runtime_episode_memory".into(),
            reason: EpisodeBoundaryReason::WaitBoundary,
            model: None,
            prompt_ref: None,
        }),
        working_set_files: vec!["src/runtime.rs".into(), "src/context.rs".into()],
        decisions: vec!["prefer explicit wake transition ordering".into()],
        carry_forward: vec!["confirm remaining wake edge case".into()],
        waiting_on: vec![],
    };

    let current_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Continue fixing the wake path in src/runtime.rs.".to_string(),
        },
    );

    let mut session = AgentState::new("default");
    session.working_memory.current_working_memory = WorkingMemorySnapshot {
        current_work_item_id: Some("work_runtime".into()),
        objective: Some("Fix wake path".into()),
        work_summary: Some("wake path patching".into()),
        working_set_files: vec!["src/runtime.rs".into()],
        pending_followups: vec!["confirm remaining wake edge case".into()],
        ..WorkingMemorySnapshot::default()
    };

    let episodes = [relevant_episode, old_episode];
    let episode_section = build_relevant_episode_memory_section(
        &episodes,
        &session,
        None,
        &current_message,
        &ContextConfig {
            prompt_budget_estimated_tokens: 280,
            max_relevant_episodes: 1,
            ..ContextConfig::default()
        },
        120,
        None,
    )
    .expect("relevant episode memory section should be present");

    assert!(episode_section.content.contains("ep_relevant"));
    assert!(episode_section
        .content
        .contains("Archived episode anchors:"));
    assert!(episode_section
        .content
        .contains("episode_ref: episode:ep_relevant"));
    assert!(episode_section
        .content
        .contains("retrieval_refs: turn:turn-stable-4, turn:turn-stable-5"));
    assert!(episode_section
        .content
        .contains("provenance_turn_ids: turn-stable-4, turn-stable-5"));
    assert!(episode_section
        .content
        .contains("work_item_ref: work_item:work_runtime"));
    assert!(episode_section
        .content
        .contains("work_summary_preview: wake path patching"));
    assert!(episode_section.content.contains("src/runtime.rs"));
    assert!(episode_section
        .content
        .contains("scope_hints_preview: keep behavior unchanged outside the wake path"));
    assert!(!episode_section.content.contains("Runtime facts"));
    assert!(!episode_section.content.contains("Model inference"));
    assert!(!episode_section.content.contains("Summary:"));
    assert!(!episode_section.content.contains("cargo test runtime"));
    assert!(!episode_section.content.contains("ep_old"));
}

#[test]
fn build_context_excludes_episode_overlapping_recent_turn_window() {
    let archived_episode = ContextEpisodeRecord {
        id: "ep_archived".into(),
        agent_id: "default".into(),
        workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
        created_at: chrono::Utc::now(),
        finalized_at: chrono::Utc::now(),
        start_turn_index: 1,
        end_turn_index: 2,
        start_message_count: Some(1),
        end_message_count: Some(4),
        boundary_reason: EpisodeBoundaryReason::HardTurnCap,
        current_work_item_id: Some("work_wake".into()),
        objective: Some("Fix wake path".into()),
        work_summary: Some("wake path patching".into()),
        scope_hints: vec![],
        source_turn_ids: vec![],
        source_refs: vec![],
        generated_by: None,
        working_set_files: vec!["src/runtime.rs".into()],
        decisions: vec![],
        carry_forward: vec![],
        waiting_on: vec![],
    };

    let overlapping_episode = ContextEpisodeRecord {
        id: "ep_recent_overlap".into(),
        start_turn_index: 4,
        end_turn_index: 5,
        ..archived_episode.clone()
    };

    let current_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Continue fixing the wake path in src/runtime.rs.".to_string(),
        },
    );

    let mut session = AgentState::new("default");
    session.working_memory.current_working_memory = WorkingMemorySnapshot {
        current_work_item_id: Some("work_wake".into()),
        objective: Some("Fix wake path".into()),
        work_summary: Some("wake path patching".into()),
        working_set_files: vec!["src/runtime.rs".into()],
        ..WorkingMemorySnapshot::default()
    };

    let episodes = [overlapping_episode, archived_episode];
    let section = build_relevant_episode_memory_section(
        &episodes,
        &session,
        None,
        &current_message,
        &ContextConfig {
            max_relevant_episodes: 3,
            ..ContextConfig::default()
        },
        240,
        Some(4),
    )
    .expect("archived episode should still be recalled");

    assert!(section.content.contains("ep_archived"));
    assert!(!section.content.contains("ep_recent_overlap"));
}

#[test]
fn build_context_orders_work_item_before_relevant_episode_memory() {
    let mut work_item =
        holon_domain::WorkItemRecord::new("default", "Fix wake path", WorkItemState::Open);
    work_item.id = "work_wake".into();
    work_item.plan_status = WorkItemPlanStatus::Ready;

    let mut agent = AgentState::new("default");
    agent.current_work_item_id = Some(work_item.id.clone());
    agent.working_memory.current_working_memory = WorkingMemorySnapshot {
        current_work_item_id: Some(work_item.id.clone()),
        objective: Some("Fix wake path".into()),
        work_summary: Some("wake path patching".into()),
        working_set_files: vec!["src/runtime.rs".into()],
        ..WorkingMemorySnapshot::default()
    };

    let episode = ContextEpisodeRecord {
        id: "ep_archived".into(),
        agent_id: "default".into(),
        workspace_id: holon_domain::AGENT_HOME_WORKSPACE_ID.into(),
        created_at: chrono::Utc::now(),
        finalized_at: chrono::Utc::now(),
        start_turn_index: 1,
        end_turn_index: 2,
        start_message_count: Some(1),
        end_message_count: Some(4),
        boundary_reason: EpisodeBoundaryReason::HardTurnCap,
        current_work_item_id: Some(work_item.id.clone()),
        objective: Some("Fix wake path".into()),
        work_summary: Some("wake path patching".into()),
        scope_hints: vec![],
        source_turn_ids: vec![],
        source_refs: vec![],
        generated_by: None,
        working_set_files: vec!["src/runtime.rs".into()],
        decisions: vec![],
        carry_forward: vec![],
        waiting_on: vec![],
    };

    let fixture = Fixture {
        work_queue: ContextWorkQueue {
            current: Some(work_item),
            ..Default::default()
        },
        turn_records: vec![TurnRecord::new("default", "turn-4", 4)],
        episodes: vec![Arc::new(episode)],
        ..Fixture::default()
    };

    let current_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Continue fixing the wake path in src/runtime.rs.".to_string(),
        },
    );

    let built = fixture
        .build_context(
            &agent,
            &execution_snapshot_for(&agent),
            &holon_domain::SkillsRuntimeView::default(),
            &current_message,
            None,
            &ContextConfig {
                recent_messages: 4,
                recent_episode_candidates: 4,
                max_relevant_episodes: 2,
                prompt_budget_estimated_tokens: 2048,
                ..ContextConfig::default()
            },
        )
        .unwrap();

    let names = built
        .plan
        .sections
        .iter()
        .map(|section| section.name.as_str())
        .collect::<Vec<_>>();
    let work_item_index = names
        .iter()
        .position(|name| *name == "current_work_item")
        .expect("current_work_item section");
    let episode_index = names
        .iter()
        .position(|name| *name == "relevant_episode_memory")
        .expect("relevant_episode_memory section");

    assert!(work_item_index < episode_index);
}
