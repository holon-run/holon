use tempfile::tempdir;

use super::*;
use crate::types::{
    AuthorityClass, ClosureOutcome, MessageBody, MessageKind, MessageOrigin, Priority,
    RuntimePosture, WaitingReason,
};

fn message(kind: MessageKind) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        kind,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue".into(),
        },
    )
}

fn closure(waiting: Option<WaitingReason>) -> ClosureDecision {
    ClosureDecision {
        outcome: if waiting.is_some() {
            ClosureOutcome::Waiting
        } else {
            ClosureOutcome::Completed
        },
        waiting_reason: waiting,
        work_signal: None,
        runtime_posture: if waiting.is_some() {
            RuntimePosture::Sleeping
        } else {
            RuntimePosture::Awake
        },
        evidence: Vec::new(),
    }
}

fn snapshot(work_id: &str, summary: &str) -> WorkingMemorySnapshot {
    WorkingMemorySnapshot {
        current_work_item_id: Some(work_id.into()),
        objective: Some(summary.into()),
        work_summary: Some(summary.into()),
        ..WorkingMemorySnapshot::default()
    }
}

#[test]
fn refresh_episode_memory_finalizes_on_active_work_switch() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let mut agent = AgentState::new("default");
    agent.turn_index = 3;
    agent.current_turn_id = Some("turn-switch-3".into());

    let previous = snapshot("work_a", "fix exporter");
    let mut current = snapshot("work_b", "review CI");
    current.working_set_files = vec!["src/export.rs".into()];
    current.pending_followups = vec!["run full suite".into()];

    let changed = refresh_episode_memory(
        &storage,
        &mut agent,
        &message(MessageKind::OperatorPrompt),
        &closure(None),
        &closure(None),
        &previous,
        &current,
    )
    .unwrap();

    assert!(changed);
    assert_eq!(agent.working_memory.archived_episode_count, 1);
    let episodes = storage.read_recent_context_episodes(4).unwrap();
    assert_eq!(episodes.len(), 1);
    assert_eq!(
        episodes[0].boundary_reason,
        EpisodeBoundaryReason::ActiveWorkSwitched
    );
    assert_eq!(episodes[0].current_work_item_id.as_deref(), Some("work_a"));
    assert!(episodes[0].scope_hints.is_empty());
    assert!(episodes[0].source_turn_ids.is_empty());
    assert!(episodes[0].source_refs.is_empty());
    assert_eq!(
        episodes[0]
            .generated_by
            .as_ref()
            .map(|generated| generated.component.as_str()),
        Some("runtime_episode_memory")
    );
    assert_eq!(episodes[0].objective.as_deref(), Some("fix exporter"));
    let next_builder = agent
        .working_memory
        .active_episode_builder
        .as_ref()
        .expect("next builder should be present");
    assert_eq!(next_builder.source_turn_ids, vec!["turn-switch-3"]);
    assert!(next_builder
        .working_set_files
        .iter()
        .any(|file| file == "src/export.rs"));
    assert!(next_builder.scope_hints.is_empty());
    assert_eq!(next_builder.current_work_item_id.as_deref(), Some("work_b"));
}

#[test]
fn refresh_episode_memory_finalizes_on_anchor_change_within_work_item() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let mut agent = AgentState::new("default");
    agent.turn_index = 4;
    agent.current_turn_id = Some("turn-anchor-review".into());

    let previous = snapshot("work_a", "draft episode anchors");
    let current = WorkingMemorySnapshot {
        objective: Some("land episode anchors".into()),
        work_summary: Some("respond to review".into()),
        ..previous.clone()
    };
    let changed = refresh_episode_memory(
        &storage,
        &mut agent,
        &message(MessageKind::OperatorPrompt),
        &closure(None),
        &closure(None),
        &previous,
        &current,
    )
    .unwrap();

    assert!(changed);
    let episodes = storage.read_recent_context_episodes(4).unwrap();
    assert_eq!(episodes.len(), 1);
    assert_eq!(
        episodes[0].boundary_reason,
        EpisodeBoundaryReason::ActiveWorkSwitched
    );
    assert_eq!(
        episodes[0].objective.as_deref(),
        Some("draft episode anchors")
    );
    let next_builder = agent
        .working_memory
        .active_episode_builder
        .as_ref()
        .expect("next builder should be present");
    assert_eq!(
        next_builder.objective.as_deref(),
        Some("land episode anchors")
    );
    assert_eq!(
        next_builder.work_summary.as_deref(),
        Some("respond to review")
    );
}

#[test]
fn refresh_episode_memory_starts_planning_anchor_without_work_item() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let mut agent = AgentState::new("default");
    agent.turn_index = 2;
    agent.current_turn_id = Some("turn-planning-anchor".into());

    let current = WorkingMemorySnapshot {
        objective: Some("plan episode retrieval anchors".into()),
        scope_hints: vec!["memory/episode.rs".into()],
        ..WorkingMemorySnapshot::default()
    };

    let changed = refresh_episode_memory(
        &storage,
        &mut agent,
        &message(MessageKind::OperatorPrompt),
        &closure(None),
        &closure(None),
        &WorkingMemorySnapshot::default(),
        &current,
    )
    .unwrap();

    assert!(changed);
    let builder = agent
        .working_memory
        .active_episode_builder
        .as_ref()
        .expect("planning anchor should start an episode");
    assert!(builder.current_work_item_id.is_none());
    assert_eq!(
        builder.objective.as_deref(),
        Some("plan episode retrieval anchors")
    );
    assert_eq!(builder.scope_hints, vec!["memory/episode.rs"]);
    assert_eq!(builder.source_turn_ids, vec!["turn-planning-anchor"]);
}

#[test]
fn refresh_episode_memory_finalizes_on_wait_boundary() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let mut agent = AgentState::new("default");
    agent.turn_index = 6;
    agent.current_turn_id = Some("turn-stable-6".into());

    let previous = snapshot("work_a", "stabilize runtime");
    let current = WorkingMemorySnapshot {
        waiting_on: vec!["wait for reviewer".into()],
        pending_followups: vec!["resume after review".into()],
        ..previous.clone()
    };
    refresh_episode_memory(
        &storage,
        &mut agent,
        &message(MessageKind::SystemTick),
        &closure(None),
        &closure(Some(crate::types::WaitingReason::AwaitingExternalChange)),
        &previous,
        &current,
    )
    .unwrap();

    let episodes = storage.read_recent_context_episodes(4).unwrap();
    assert_eq!(episodes.len(), 1);
    assert_eq!(
        episodes[0].boundary_reason,
        EpisodeBoundaryReason::WaitBoundary
    );
    assert!(episodes[0]
        .carry_forward
        .iter()
        .any(|item| item.contains("resume after review")));
    assert!(episodes[0]
        .waiting_on
        .iter()
        .any(|item| item.contains("wait for reviewer")));
    assert_eq!(episodes[0].source_turn_ids, vec!["turn-stable-6"]);
    assert_eq!(episodes[0].source_refs, vec!["turn:turn-stable-6"]);
}

#[test]
fn refresh_episode_memory_skips_empty_turns_without_material_state() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let mut agent = AgentState::new("default");
    agent.turn_index = 2;

    let changed = refresh_episode_memory(
        &storage,
        &mut agent,
        &message(MessageKind::SystemTick),
        &closure(None),
        &closure(None),
        &WorkingMemorySnapshot::default(),
        &WorkingMemorySnapshot::default(),
    )
    .unwrap();

    assert!(!changed);
    assert!(agent.working_memory.active_episode_builder.is_none());
    assert!(storage.read_recent_context_episodes(4).unwrap().is_empty());
}

#[test]
fn refresh_episode_memory_starts_next_builder_after_boundary_turn() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let mut agent = AgentState::new("default");
    agent.turn_index = 5;

    let previous = snapshot("work_a", "finish exporter");
    let current = snapshot("work_b", "stabilize runtime");

    refresh_episode_memory(
        &storage,
        &mut agent,
        &message(MessageKind::OperatorPrompt),
        &closure(None),
        &closure(None),
        &previous,
        &current,
    )
    .unwrap();

    let episodes = storage.read_recent_context_episodes(4).unwrap();
    assert_eq!(episodes[0].end_turn_index, 4);
    assert_eq!(
        agent
            .working_memory
            .active_episode_builder
            .as_ref()
            .map(|builder| builder.start_turn_index),
        Some(5)
    );
}
