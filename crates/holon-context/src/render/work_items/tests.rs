use super::*;
use holon_domain::{
    work_item_scheduling::{WorkItemFocus, WorkItemSchedulingReasonCode},
    WorkItemReadiness, WorkItemSchedulingState, WorkItemState,
};

fn candidate(
    id: &str,
    candidate_class: WorkItemCandidateClass,
    state: WorkItemState,
) -> WorkItemSchedulingProjection {
    let mut work_item = WorkItemRecord::new("agent", format!("{id} objective"), state);
    work_item.id = id.into();
    WorkItemSchedulingProjection {
        work_item,
        scheduling_state: WorkItemSchedulingState::Runnable,
        readiness: WorkItemReadiness::Runnable,
        candidate_class,
        focus: WorkItemFocus::Queued,
        is_current: false,
        is_runnable: true,
        has_active_waits: false,
        has_active_task_waits: false,
        has_triggered_waits: false,
        last_triggered_at: None,
        current_todo: None,
        active_wait_conditions: Vec::new(),
        reason_code: WorkItemSchedulingReasonCode::Runnable,
        diagnostics: Vec::new(),
    }
}

#[test]
fn candidates_follow_prepared_ranking_and_omit_unreported_completion() {
    let queue = ContextWorkQueue {
        triggered_blocked: vec![candidate(
            "triggered",
            WorkItemCandidateClass::TriggeredBlocked,
            WorkItemState::Open,
        )],
        current_runnable: Some(candidate(
            "current",
            WorkItemCandidateClass::CurrentRunnable,
            WorkItemState::Open,
        )),
        queued_runnable: vec![candidate(
            "queued",
            WorkItemCandidateClass::QueuedRunnable,
            WorkItemState::Open,
        )],
        completed_recent: vec![
            candidate(
                "missing",
                WorkItemCandidateClass::CompletedRecent,
                WorkItemState::Completed,
            ),
            candidate(
                "reported",
                WorkItemCandidateClass::CompletedRecent,
                WorkItemState::Completed,
            ),
        ],
        ..Default::default()
    };
    let content = render_work_item_candidates(
        &queue,
        Some("current"),
        |record| {
            (record.id == "reported").then_some(CompletionReport {
                text: "<state_anchor>Goal: inspect runtime</state_anchor>\nFirst line\nSecond line",
                brief_id: Some("report"),
            })
        },
        &BTreeMap::new(),
    );
    assert_eq!(
        content.as_deref(),
        Some(concat!(
            "Work item candidates by scheduler ranking:\n",
            "Triggered work items:\n",
            "- [triggered_blocked] triggered :: triggered objective\n",
            "Queued runnable work items:\n",
            "- [queued_runnable] queued :: queued objective\n",
            "Recently completed work items:\n",
            "- [completed_recent] reported :: reported objective\n",
            "  - Result ref: brief:report\n",
            "  - Completion summary: <state_anchor>Goal: inspect runtime</state_anchor> First line Second line"
        ))
    );
}

#[test]
fn waiting_on_tasks_work_items_render_when_not_focused() {
    let mut task_waiting = candidate(
        "work_pr_5720",
        WorkItemCandidateClass::Blocked,
        WorkItemState::Open,
    );
    task_waiting.scheduling_state = WorkItemSchedulingState::WaitingTask;
    task_waiting.readiness = WorkItemReadiness::Blocked;
    task_waiting.is_runnable = false;
    task_waiting.has_active_waits = true;
    task_waiting.has_active_task_waits = true;
    task_waiting.active_wait_conditions = vec![WaitConditionRecord {
        id: "wait_1".into(),
        agent_id: "agent".into(),
        work_item_id: Some("work_pr_5720".into()),
        status: holon_domain::WaitConditionStatus::Active,
        kind: holon_domain::WaitConditionKind::Task,
        source: Some("WaitFor".into()),
        subject_ref: Some("task_1".into()),
        waiting_for: "cargo test targeted suite".into(),
        wake_sources: Vec::new(),
        continuation: None,
        created_at: chrono::DateTime::UNIX_EPOCH,
        updated_at: chrono::DateTime::UNIX_EPOCH,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    }
    .into()];

    let queue = ContextWorkQueue {
        waiting_on_tasks: vec![task_waiting],
        ..Default::default()
    };
    let content = render_work_item_candidates(&queue, None, |_| None, &BTreeMap::new());
    assert_eq!(
        content.as_deref(),
        Some(concat!(
            "Work item candidates by scheduler ranking:\n",
            "Waiting on tasks:\n",
            "- [waiting_task] work_pr_5720 :: work_pr_5720 objective :: waiting_for=cargo test targeted suite"
        ))
    );
}
