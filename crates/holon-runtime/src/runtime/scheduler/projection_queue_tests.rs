use super::*;
use crate::types::{TodoItem, TodoItemState, WorkItemPlanStatus, WorkItemState};
use crate::work_item_scheduling::{
    derive_work_item_scheduling, WorkItemSchedulingFacts, WorkItemSchedulingProjection,
};
use std::collections::BTreeMap;

fn presence_projection(
    current: Option<WorkItemSchedulingState>,
    queued: usize,
    authority: u8,
) -> SchedulerProjection {
    let state = AgentState::new("agent");
    let mut observed = observations();
    observed.has_interrupted_replay = false;
    observed.active_timers = 0;
    let mut projection = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&state),
        0,
        WorkQueueReadModel::default(),
        observed,
        Utc::now(),
    );
    let mut record = WorkItemRecord::new("agent", "objective", WorkItemState::Open);
    record.id = "current 汉🦀".repeat(37);
    record.plan_status = WorkItemPlanStatus::Ready;
    projection.current_work_item = current.map(|_| record.clone());
    projection.current_work_item_scheduling_state = current;
    projection.queued_runnable_work_items = (0..queued)
        .map(|index| {
            let mut record = record.clone();
            record.id = format!("queued-{index} 汉🦀").repeat(31);
            record
        })
        .collect();
    projection.queued_work_items = queued;
    projection.canonical_work_states = match authority {
        0 => None,
        1 => Some(HashMap::new()),
        2 | 3 => Some(
            projection
                .current_work_item
                .iter()
                .chain(projection.queued_runnable_work_items.iter())
                .map(|record| {
                    (
                        record.id.clone(),
                        CanonicalWorkExecutionState::Runnable {
                            source_revision: record.revision + u64::from(authority == 3),
                            generation: 17,
                        },
                    )
                })
                .collect(),
        ),
        _ => unreachable!(),
    };
    projection
}

#[derive(Clone, Copy)]
enum ReactivationSource {
    Current,
    Queue(usize),
}

type ReactivationChoice = Option<(ReactivationSource, WorkReactivationMode)>;
type CurrentCase = (
    Option<WorkItemSchedulingState>,
    ReactivationChoice,
    ReactivationChoice,
);

const CURRENT: ReactivationChoice = Some((
    ReactivationSource::Current,
    WorkReactivationMode::ContinueActive,
));
const QUEUE_HEAD: ReactivationChoice = Some((
    ReactivationSource::Queue(0),
    WorkReactivationMode::ActivateQueued,
));
// Each row names the expected choice with an empty and with a populated queue.
const NO_CURRENT: CurrentCase = (None, None, QUEUE_HEAD);
const RUNNABLE_CURRENT: CurrentCase = (Some(WorkItemSchedulingState::Runnable), CURRENT, CURRENT);
const WAITING_CURRENT: CurrentCase = (
    Some(WorkItemSchedulingState::WaitingOperator),
    None,
    QUEUE_HEAD,
);
const BLOCKED_CURRENT: CurrentCase = (Some(WorkItemSchedulingState::Blocked), None, QUEUE_HEAD);

// None denies reactivation; Some contains the generation returned when authorized.
const AUTHORITY_CASES: [(u8, Option<Option<u64>>); 4] = [
    (0, Some(None)),     // legacy, no canonical state
    (1, None),           // missing canonical record
    (2, Some(Some(17))), // matching revision
    (3, None),           // stale revision
];

fn expected_reactivation(
    projection: &SchedulerProjection,
    choice: ReactivationChoice,
    generation: Option<Option<u64>>,
) -> Option<(&WorkItemRecord, WorkReactivationMode, Option<u64>)> {
    let ((source, mode), generation) = choice.zip(generation)?;
    let record = match source {
        ReactivationSource::Current => projection.current_work_item.as_ref().unwrap(),
        ReactivationSource::Queue(index) => projection
            .queued_runnable_work_items
            .iter()
            .nth(index)
            .unwrap(),
    };
    Some((record, mode, generation))
}

#[test]
fn borrowed_reactivation_presence_matches_signal_and_retains_original_records() {
    for (current, empty_queue, populated_queue) in [
        NO_CURRENT,
        RUNNABLE_CURRENT,
        WAITING_CURRENT,
        BLOCKED_CURRENT,
    ] {
        for (queued, choice) in [(0, empty_queue), (1, populated_queue), (2, populated_queue)] {
            for (authority, generation) in AUTHORITY_CASES {
                let projection = presence_projection(current, queued, authority);
                let original = projection.clone();
                let expected = expected_reactivation(&projection, choice, generation);
                let with_generation = projection.work_reactivation_work_item_with_generation();
                let borrowed = projection.work_reactivation_work_item();
                assert_eq!(
                    with_generation, expected,
                    "current={current:?}, queued={queued}, authority={authority}",
                );
                assert_eq!(borrowed, expected.map(|(source, mode, _)| (source, mode)));
                let signal = projection.work_reactivation_signal();
                assert_eq!(signal.is_some(), expected.is_some());
                if let Some((source, mode, _)) = expected {
                    let signal = signal.unwrap();
                    assert_eq!(source.id, signal.work_item_id);
                    assert_eq!(source.state, signal.state);
                    assert_eq!(mode, signal.reactivation_mode);
                    for record in [with_generation.unwrap().0, borrowed.unwrap().0] {
                        assert!(std::ptr::eq(record, source));
                    }
                }
                assert_eq!(projection, original);
            }
        }
    }
}

#[test]
fn borrowed_reactivation_presence_preserves_wait_guard_and_replay_priority() {
    for (current, empty_queue, populated_queue) in [NO_CURRENT, RUNNABLE_CURRENT, WAITING_CURRENT] {
        for (queued, choice) in [(0, empty_queue), (2, populated_queue)] {
            for (authority, generation) in AUTHORITY_CASES {
                let wait_without_replay = choice.zip(generation).is_none().then_some((
                    SchedulerDecisionKind::WaitForExternalChange,
                    "active_agent_waiting_intents",
                ));
                for (replay, expected) in [(false, wait_without_replay), (true, None)] {
                    let mut projection = presence_projection(current, queued, authority);
                    projection.has_interrupted_replay = replay;
                    projection.active_waiting_intents = 1;
                    projection.active_agent_waiting_intents = 1;
                    projection.active_timers = 1;
                    let decision = super::super::wait_decision_for_projection(&projection);
                    assert_eq!(
                        decision.as_ref().map(|decision| (decision.kind.clone(), decision.reason.as_str())),
                        expected,
                        "current={current:?}, queued={queued}, authority={authority}, replay={replay}",
                    );
                }
            }
        }
    }
}

fn observations() -> SchedulerObservations<'static> {
    SchedulerObservations {
        active_tasks: Vec::new(),
        has_interrupted_replay: true,
        active_wait_conditions: &[],
        activation_waits: Vec::new(),
        execution_snapshot: None,
        active_timers: 3,
        runtime_error: true,
    }
}

fn queue() -> WorkQueueReadModel {
    let mut record = WorkItemRecord::new("agent", "objective 汉🦀".repeat(71), WorkItemState::Open);
    record.id = "current".into();
    record.plan_status = WorkItemPlanStatus::Ready;
    record.todo_list = vec![TodoItem {
        text: "nested Todo 汉🦀".repeat(43),
        state: TodoItemState::InProgress,
    }];
    let mut item = derive_work_item_scheduling(WorkItemSchedulingFacts {
        work_item: &record,
        is_current: true,
        is_yielded: false,
        active_wait_conditions: &[],
        trigger_delivery_by_id: &BTreeMap::new(),
    });
    item.scheduling_state = WorkItemSchedulingState::WaitingOperator;
    item.has_active_waits = true;
    // Fill every display group, including those the scheduler never retains.
    WorkQueueReadModel {
        current: Some(record.clone()),
        queued_blocked: vec![record],
        items: vec![item.clone()],
        current_runnable: Some(item.clone()),
        triggered_blocked: vec![item.clone()],
        queued_runnable: vec![item.clone()],
        yielded: vec![item.clone()],
        waiting_for_operator: vec![item.clone()],
        blocked: vec![item.clone()],
        completing: vec![item.clone()],
        completed_recent: vec![item],
    }
}

fn retained_queue() -> WorkQueueReadModel {
    let mut queue = queue();
    let template = queue.items[0].clone();
    queue.items = (0..3)
        .map(|index| {
            let mut item = template.clone();
            item.work_item.id = "duplicate payload ID 汉🦀".into();
            item.work_item.objective.push_str(&index.to_string());
            item.work_item.blocked_by = Some("retained blocker 汉🦀".repeat(31));
            item.is_current = index == 1;
            item
        })
        .collect();
    queue.queued_runnable = queue.items.iter().rev().cloned().collect();
    queue
}

#[test]
fn shared_runnable_selection_preserves_values_order_filter_and_last_holder() -> Result<()> {
    let source = retained_queue().into_state_queue()?;
    let mut shared = SchedulerRunnableWork::Shared(
        source
            .queued_runnable
            .iter()
            .map(|item| item.work_item.clone())
            .collect(),
    );
    let mut owned: SchedulerRunnableWork = shared.iter().cloned().collect();
    assert_eq!(shared, owned);
    assert_eq!(
        serde_json::to_value(&shared)?,
        serde_json::to_value(&owned)?
    );
    for (record, original) in shared.iter().zip(&source.queued_runnable) {
        assert!(std::ptr::eq(record, &*original.work_item));
    }
    shared.retain(|item| !item.objective.ends_with('1'));
    owned.retain(|item| !item.objective.ends_with('1'));
    assert_eq!(shared.len(), 2);
    assert_eq!(shared, owned);
    let last = shared.clone();
    drop(source);
    drop(shared);
    assert_eq!(last, owned);
    drop(last);
    Ok(())
}

fn wait_projection_item(
    id: &str,
    scheduling_state: WorkItemSchedulingState,
    is_current: bool,
    has_active_waits: bool,
    has_active_task_waits: bool,
) -> WorkItemSchedulingProjection {
    let mut record = WorkItemRecord::new("agent", format!("objective {id}"), WorkItemState::Open);
    record.id = id.into();
    let mut item = derive_work_item_scheduling(WorkItemSchedulingFacts {
        work_item: &record,
        is_current,
        is_yielded: false,
        active_wait_conditions: &[],
        trigger_delivery_by_id: &BTreeMap::new(),
    });
    item.scheduling_state = scheduling_state;
    item.is_current = is_current;
    item.has_active_waits = has_active_waits;
    item.has_active_task_waits = has_active_task_waits;
    item
}

#[test]
fn queue_adapters_agree_and_select_the_first_eligible_waiting_item() {
    let state = AgentState::new("agent");
    let now = Utc::now();
    let mut queue = WorkQueueReadModel::default();
    // Neither current nor waiting: never eligible.
    queue.items.push(wait_projection_item(
        "idle-item",
        WorkItemSchedulingState::Runnable,
        false,
        false,
        false,
    ));
    // Active task waits alone do NOT make a waiting item eligible: it is
    // skipped even though nothing eligible precedes it in queue order.
    queue.items.push(wait_projection_item(
        "skipped-task-waits",
        WorkItemSchedulingState::WaitingTask,
        false,
        false,
        true,
    ));
    // Active waits alone make a waiting item eligible.
    queue.items.push(wait_projection_item(
        "first-external",
        WorkItemSchedulingState::WaitingExternal,
        false,
        true,
        false,
    ));
    queue.items.push(wait_projection_item(
        "second-waiting",
        WorkItemSchedulingState::WaitingOperator,
        false,
        true,
        false,
    ));
    let current = wait_projection_item(
        "current-item",
        WorkItemSchedulingState::Runnable,
        true,
        false,
        false,
    );
    queue.current = Some(current.work_item.clone());
    queue.items.push(current);
    queue.queued_runnable.push(wait_projection_item(
        "queued-runnable",
        WorkItemSchedulingState::Runnable,
        false,
        false,
        false,
    ));

    let borrowed = SchedulerProjection::from_borrowed_observations(
        SchedulerAgentSnapshot::from_state(&state),
        5,
        &queue,
        observations(),
        now,
    );
    // Hand-computed selection: the first eligible item in queue order wins,
    // regardless of which eligibility flag makes it eligible.
    assert_eq!(
        borrowed.waiting_work_item.as_ref().unwrap().id,
        "first-external"
    );
    assert_eq!(
        borrowed.waiting_work_item_scheduling_state,
        Some(WorkItemSchedulingState::WaitingExternal)
    );
    assert_eq!(
        borrowed.current_work_item.as_ref().unwrap().id,
        "current-item"
    );
    assert_eq!(
        borrowed.current_work_item_scheduling_state,
        Some(WorkItemSchedulingState::Runnable)
    );
    assert_eq!(borrowed.queued_work_items, 1);
    assert_eq!(
        borrowed
            .queued_runnable_work_items
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        vec!["queued-runnable"]
    );

    // The owned adapter moves its own copies but reaches the same projection.
    let owned = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&state),
        5,
        queue.clone(),
        observations(),
        now,
    );
    assert_eq!(owned, borrowed);
    // The borrowed adapter leaves every source queue group untouched.
    assert_eq!(queue.items.len(), 5);
    assert_eq!(queue.items[2].work_item.id, "first-external");
    assert_eq!(queue.queued_runnable.len(), 1);
}

#[test]
fn active_task_observations_stay_background_and_non_blocking() {
    use crate::types::TaskKind;
    let state = AgentState::new("agent");
    let now = Utc::now();
    // No active tasks: nothing blocks.
    let empty = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&state),
        0,
        WorkQueueReadModel::default(),
        observations(),
        now,
    );
    assert!(!empty.has_blocking_active_tasks);

    let mut observed = observations();
    observed.active_tasks.push(TaskRecord {
        id: "observed-task".into(),
        agent_id: state.id.clone(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("current 汉🦀".into()),
        summary: Some("task summary 汉🦀".into()),
        detail: None,
        recovery: None,
    });
    let projection = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&state),
        0,
        WorkQueueReadModel::default(),
        observed,
        now,
    );
    // Active tasks are background observations, never scheduler-blocking.
    assert!(!projection.has_blocking_active_tasks);
    assert_eq!(projection.active_tasks.len(), 1);
    assert_eq!(projection.active_tasks[0].id, "observed-task");
    assert_eq!(
        projection.active_tasks[0].work_item_id.as_deref(),
        Some("current 汉🦀")
    );
}
