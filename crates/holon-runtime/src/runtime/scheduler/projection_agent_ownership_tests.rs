use super::*;
use crate::types::{PendingWakeHint, TurnTerminalRecord, WorkItemState};

fn observations() -> SchedulerObservations<'static> {
    SchedulerObservations {
        active_tasks: Vec::new(),
        has_interrupted_replay: true,
        active_wait_conditions: &[],
        activation_waits: Vec::new(),
        execution_snapshot: None,
        active_timers: 7,
        runtime_error: true,
    }
}

#[test]
fn agent_snapshot_projection_reports_hand_computed_behavior_fields() {
    let now = Utc::now();
    let mut state = AgentState::new("agent 汉🦀");
    state.status = AgentStatus::AwakeRunning;
    state.current_run_id = Some("run 汉🦀".into());
    state.pending_wake_hint = Some(PendingWakeHint {
        reason: "wake".into(),
        description: None,
        source: None,
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: None,
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: now,
    });
    state.last_turn_terminal = Some(TurnTerminalRecord {
        turn_id: "turn".into(),
        turn_index: 17,
        kind: TurnTerminalKind::Interrupted,
        reason: Some("not retained".into()),
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: now,
        duration_ms: 29,
    });

    let snapshot = SchedulerAgentSnapshot::from_state(&state);
    assert_eq!(snapshot.id, "agent 汉🦀");
    assert_eq!(snapshot.active_run_id.as_deref(), Some("run 汉🦀"));
    assert!(snapshot.pending_wake_hint);
    assert_eq!(
        snapshot.last_turn_terminal,
        Some(TurnTerminalKind::Interrupted)
    );

    let mut queue = WorkQueueReadModel::default();
    let mut current = WorkItemRecord::new("agent", "current objective 汉🦀", WorkItemState::Open);
    current.id = "current 汉🦀".into();
    queue.current = Some(current);
    let projection =
        SchedulerProjection::from_observations(snapshot, 3, queue, observations(), now);
    // Hand-computed behavior fields for this fixture: the snapshot feeds the
    // projection identity and wake facts, the queue feeds the current item.
    assert_eq!(projection.agent_id, "agent 汉🦀");
    assert_eq!(projection.active_run_id.as_deref(), Some("run 汉🦀"));
    assert!(projection.turn_in_progress);
    assert!(projection.pending_wake_hint);
    assert_eq!(
        projection.last_turn_terminal,
        Some(TurnTerminalKind::Interrupted)
    );
    assert_eq!(
        projection.current_work_item.as_ref().unwrap().id,
        "current 汉🦀"
    );
    assert_eq!(projection.queued_work_items, 0);
    assert_eq!(projection.active_timers, 7);
    assert!(projection.runtime_error);

    // Without an active run the turn is not in progress and no wake fact escapes.
    let mut idle = AgentState::new("agent 汉🦀");
    idle.status = AgentStatus::AwakeIdle;
    let idle_projection = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&idle),
        0,
        WorkQueueReadModel::default(),
        observations(),
        now,
    );
    assert!(!idle_projection.turn_in_progress);
    assert!(!idle_projection.pending_wake_hint);
    assert_eq!(idle_projection.last_turn_terminal, None);
    assert_eq!(idle_projection.current_work_item, None);
    assert!(idle_projection
        .canonical_work_states
        .as_ref()
        .unwrap()
        .is_empty());
}
