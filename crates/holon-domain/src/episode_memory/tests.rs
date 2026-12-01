use super::*;
use crate::{AuthorityClass, MessageBody, MessageOrigin, Priority, WaitingReason};

fn frozen() -> FrozenEpisodeMemoryValues {
    FrozenEpisodeMemoryValues {
        timestamp: "2026-10-12T00:00:00Z".parse().unwrap(),
        initial_builder_id: "episode-initial".into(),
        fallback_builder_id: "episode-fallback".into(),
        next_builder_id: "episode-next".into(),
        audit_event_id: "audit-finalized".into(),
    }
}

fn closure(waiting: bool) -> ClosureDecision {
    ClosureDecision {
        outcome: if waiting {
            ClosureOutcome::Waiting
        } else {
            ClosureOutcome::Completed
        },
        waiting_reason: waiting.then_some(WaitingReason::AwaitingOperatorInput),
        work_signal: None,
        runtime_posture: if waiting {
            RuntimePosture::Sleeping
        } else {
            RuntimePosture::Awake
        },
        evidence: Vec::new(),
    }
}

fn snapshot(id: &str) -> WorkingMemorySnapshot {
    WorkingMemorySnapshot {
        current_work_item_id: Some(id.into()),
        objective: Some(id.into()),
        work_summary: Some(id.into()),
        ..Default::default()
    }
}

fn trigger(kind: MessageKind) -> MessageEnvelope {
    MessageEnvelope::new(
        "agent-a",
        kind,
        MessageOrigin::System {
            subsystem: "test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue".into(),
        },
    )
}

#[test]
fn empty_dispatch_is_a_pure_noop_plan() {
    let agent = AgentState::new("agent-a");
    let trigger = trigger(MessageKind::InternalFollowup);
    let closure = closure(false);
    let snapshot = WorkingMemorySnapshot::default();
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: agent.current_turn_id.as_deref().unwrap_or("dispatch-test"),
            trigger: &trigger,
            prior_closure: &closure,
            current_closure: &closure,
            previous_snapshot: &snapshot,
            current_snapshot: &snapshot,
        },
        &frozen(),
    );
    assert_eq!(plan.candidate, agent);
    assert!(!plan.outcome.business_fields_changed);
    assert!(plan.finalized_episode.is_none());
    assert!(plan.audit_events.is_empty());
}

#[test]
fn active_work_switch_finalizes_before_merging_current_turn() {
    let frozen = frozen();
    let previous = snapshot("work-a");
    let current = snapshot("work-b");
    let mut agent = AgentState::new("agent-a");
    agent.turn_index = 3;
    agent.current_turn_id = Some("turn-3".into());
    let mut builder = frozen_builder(&previous, 1, "episode-prior", frozen.timestamp);
    builder.latest_turn_index = 2;
    builder.source_turn_ids = vec!["turn-1".into(), "turn-2".into()];
    agent.working_memory.active_episode_id = Some(builder.id.clone());
    agent.working_memory.active_episode_builder = Some(builder);
    let trigger = trigger(MessageKind::InternalFollowup);
    let closure = closure(false);
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: agent.current_turn_id.as_deref().unwrap_or("dispatch-test"),
            trigger: &trigger,
            prior_closure: &closure,
            current_closure: &closure,
            previous_snapshot: &previous,
            current_snapshot: &current,
        },
        &frozen,
    );
    let episode = plan.finalized_episode.as_ref().unwrap();
    assert_eq!(episode.end_turn_index, 2);
    assert_eq!(episode.source_turn_ids, ["turn-1", "turn-2"]);
    assert_eq!(episode.current_work_item_id.as_deref(), Some("work-a"));
    let next = plan
        .candidate
        .working_memory
        .active_episode_builder
        .as_ref()
        .unwrap();
    assert_eq!(next.start_turn_index, 3);
    assert_eq!(next.source_turn_ids, ["turn-3"]);
    assert_eq!(plan.outcome.compression_epoch_after, 1);
    assert_eq!(plan.outcome.archived_episode_count_after, 1);
    let repeated = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: agent.current_turn_id.as_deref().unwrap_or("dispatch-test"),
            trigger: &trigger,
            prior_closure: &closure,
            current_closure: &closure,
            previous_snapshot: &previous,
            current_snapshot: &current,
        },
        &frozen,
    );
    assert_eq!(plan.candidate, repeated.candidate);
    assert_eq!(plan.finalized_episode, repeated.finalized_episode);
    assert_eq!(plan.audit_events, repeated.audit_events);
}

#[test]
fn wait_boundary_merges_current_turn_before_finalizing() {
    let mut agent = AgentState::new("agent-a");
    agent.turn_index = 4;
    agent.current_turn_id = Some("turn-4".into());
    let snapshot = snapshot("work-a");
    let trigger = trigger(MessageKind::InternalFollowup);
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: agent.current_turn_id.as_deref().unwrap_or("dispatch-test"),
            trigger: &trigger,
            prior_closure: &closure(false),
            current_closure: &closure(true),
            previous_snapshot: &snapshot,
            current_snapshot: &snapshot,
        },
        &frozen(),
    );
    let episode = plan.finalized_episode.unwrap();
    assert_eq!(episode.boundary_reason, EpisodeBoundaryReason::WaitBoundary);
    assert_eq!(episode.source_turn_ids, ["turn-4"]);
    let next = plan
        .candidate
        .working_memory
        .active_episode_builder
        .unwrap();
    assert_eq!(next.start_turn_index, 5);
    assert!(next.source_turn_ids.is_empty());
}

#[test]
fn stop_cleared_state_still_records_the_actual_dispatch_turn() {
    let mut agent = AgentState::new("agent-a");
    agent.turn_index = 4;
    agent.current_turn_id = None;
    let snapshot = snapshot("work-a");
    let trigger = trigger(MessageKind::Control);
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: "stop-dispatch-4",
            trigger: &trigger,
            prior_closure: &closure(false),
            current_closure: &closure(true),
            previous_snapshot: &snapshot,
            current_snapshot: &snapshot,
        },
        &frozen(),
    );
    let episode = plan.finalized_episode.as_ref().unwrap();
    assert_eq!(episode.source_turn_ids, ["stop-dispatch-4"]);
    assert_eq!(episode.source_refs, ["turn:stop-dispatch-4"]);
    assert!(plan.candidate.current_turn_id.is_none());
}

#[test]
fn task_rejoin_precedes_active_work_switch() {
    let mut agent = AgentState::new("agent-a");
    agent.turn_index = 8;
    agent.current_turn_id = Some("turn-8".into());
    let previous = snapshot("work-a");
    let current = snapshot("work-b");
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: agent.current_turn_id.as_deref().unwrap_or("dispatch-test"),
            trigger: &trigger(MessageKind::TaskResult),
            prior_closure: &closure(true),
            current_closure: &closure(false),
            previous_snapshot: &previous,
            current_snapshot: &current,
        },
        &frozen(),
    );
    assert_eq!(
        plan.finalized_episode.unwrap().boundary_reason,
        EpisodeBoundaryReason::TaskRejoined
    );
    assert_eq!(
        plan.candidate
            .working_memory
            .active_episode_builder
            .unwrap()
            .start_turn_index,
        9
    );
}

#[test]
fn hard_turn_cap_preserves_the_existing_boundary_and_bounded_source_list() {
    let mut agent = AgentState::new("agent-a");
    let snapshot = snapshot("work-a");
    agent.turn_index = 13;
    agent.current_turn_id = Some("turn-13".into());
    let mut builder = frozen_builder(&snapshot, 1, "episode-prior", frozen().timestamp);
    builder.latest_turn_index = 12;
    builder.source_turn_ids = (1..=12).map(|index| format!("turn-{index}")).collect();
    agent.working_memory.active_episode_id = Some(builder.id.clone());
    agent.working_memory.active_episode_builder = Some(builder);
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: agent.current_turn_id.as_deref().unwrap_or("dispatch-test"),
            trigger: &trigger(MessageKind::InternalFollowup),
            prior_closure: &closure(false),
            current_closure: &closure(false),
            previous_snapshot: &snapshot,
            current_snapshot: &snapshot,
        },
        &frozen(),
    );
    let episode = plan.finalized_episode.unwrap();
    assert_eq!(episode.boundary_reason, EpisodeBoundaryReason::HardTurnCap);
    assert_eq!(episode.end_turn_index, 13);
    assert_eq!(episode.source_turn_ids.len(), 12);
    assert!(!episode.source_turn_ids.iter().any(|id| id == "turn-13"));
    assert_eq!(
        plan.candidate
            .working_memory
            .active_episode_builder
            .unwrap()
            .start_turn_index,
        14
    );
}

#[test]
fn fallback_work_switch_archive_preserves_empty_legacy_source_evidence() {
    let mut agent = AgentState::new("agent-a");
    agent.turn_index = 2;
    agent.current_turn_id = Some("turn-2".into());
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &agent,
            actual_dispatch_turn_id: agent.current_turn_id.as_deref().unwrap_or("dispatch-test"),
            trigger: &trigger(MessageKind::InternalFollowup),
            prior_closure: &closure(false),
            current_closure: &closure(false),
            previous_snapshot: &snapshot("work-a"),
            current_snapshot: &snapshot("work-b"),
        },
        &frozen(),
    );
    let episode = plan.finalized_episode.unwrap();
    assert_eq!(episode.id, "episode-fallback");
    assert_eq!((episode.start_turn_index, episode.end_turn_index), (1, 1));
    assert!(episode.source_turn_ids.is_empty());
    assert!(episode.source_refs.is_empty());
    assert_eq!(episode.generated_by.unwrap().model, None);
}
