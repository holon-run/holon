mod support;

use chrono::TimeDelta;
use holon_domain::{AgentStatus, WorkItemRecord, WorkItemSchedulingState, WorkItemState};
use holon_scheduler::decision::{
    decide_next_action, idle_boundary_decision, wait_decision_for_projection, SchedulerBoundary,
    SchedulerDecisionKind, SchedulerDuplicateEvidence, SchedulerIdleSignal, SchedulerInput,
};

use support::facts;

#[test]
fn idle_control_posture_and_wait_facts_preserve_precedence() {
    let mut observation = facts(&[]);
    observation.status = AgentStatus::Stopped;
    observation.active_waiting_intents = 1;
    observation.active_agent_waiting_intents = 1;
    let decision = idle_boundary_decision(&observation, "fixture");
    assert_eq!(decision.kind, SchedulerDecisionKind::Stop);
    assert_eq!(decision.reason, "stopped");

    observation.status = AgentStatus::Asleep;
    let decision = idle_boundary_decision(&observation, "fixture");
    assert_eq!(decision.kind, SchedulerDecisionKind::WaitForExternalChange);
    assert_eq!(decision.reason, "active_agent_waiting_intents");

    observation.active_waiting_intents = 0;
    observation.active_agent_waiting_intents = 0;
    observation.queue_len = 1;
    let decision = idle_boundary_decision(&observation, "fixture");
    assert_eq!(decision.kind, SchedulerDecisionKind::Noop);
    assert_eq!(decision.reason, "queue_not_empty");
}

#[test]
fn operator_recheck_stops_blocking_only_after_an_unconsumed_deadline() {
    let now = facts(&[]).now;
    let past = now - TimeDelta::seconds(30);
    let future = now + TimeDelta::hours(1);
    for (deadline, consumed, expected) in [
        (past, None, None),
        (
            past,
            Some(past + TimeDelta::seconds(5)),
            Some(SchedulerDecisionKind::WaitForOperator),
        ),
        (future, None, Some(SchedulerDecisionKind::WaitForOperator)),
    ] {
        let mut work_item = WorkItemRecord::new("default", "waiting", WorkItemState::Open);
        work_item.recheck_at = Some(deadline);
        work_item.recheck_consumed_at = consumed;
        let mut observation = facts(&[]);
        observation.waiting_work_item = Some(&work_item);
        observation.waiting_work_item_scheduling_state =
            Some(WorkItemSchedulingState::WaitingOperator);
        assert_eq!(
            wait_decision_for_projection(&observation).map(|decision| decision.kind),
            expected
        );
    }
}

#[test]
fn decide_next_action_records_duplicate_tick_evidence() {
    let mut work_item = WorkItemRecord::new("default", "queued work", WorkItemState::Open);
    work_item.id = "work-queued".into();
    work_item.revision = 3;
    let decision = decide_next_action(
        &facts(&[]),
        SchedulerBoundary::IdleTick,
        SchedulerInput::IdleSignal(SchedulerIdleSignal::QueuedAvailable {
            work_item: &work_item,
            work_item_generation: None,
            duplicate: Some(SchedulerDuplicateEvidence::QueuedAvailableMessage(
                "msg-1".into(),
            )),
        }),
    );
    assert_eq!(decision.kind, SchedulerDecisionKind::Noop);
    assert_eq!(decision.reason, "duplicate_queued_available");
    assert!(decision
        .evidence
        .iter()
        .any(|entry| entry == "message_id=msg-1"));
}
