use super::WorkQueueReadModel;
use crate::types::WorkItemSchedulingState;
pub(crate) use holon_context::render::work_items::ContextWorkQueue;
use holon_context::render::work_items::{
    CONTEXT_BLOCKED_LIMIT, CONTEXT_COMPLETED_RECENT_LIMIT, CONTEXT_COMPLETING_LIMIT,
    CONTEXT_QUEUED_RUNNABLE_LIMIT, CONTEXT_TRIGGERED_BLOCKED_LIMIT,
    CONTEXT_WAITING_FOR_OPERATOR_LIMIT, CONTEXT_WAITING_ON_TASKS_LIMIT, CONTEXT_YIELDED_LIMIT,
};
use holon_domain::work_item_scheduling::WorkItemCandidateClass;

impl From<WorkQueueReadModel> for ContextWorkQueue {
    fn from(queue: WorkQueueReadModel) -> Self {
        let select = |predicate: &dyn Fn(&super::WorkItemSchedulingProjection) -> bool, limit| {
            queue
                .items
                .iter()
                .filter(|item| predicate(item))
                .take(limit)
                .cloned()
                .collect::<Vec<_>>()
        };
        Self {
            current: queue.current,
            current_runnable: queue.current_runnable,
            triggered_blocked: select(
                &|item| item.candidate_class == WorkItemCandidateClass::TriggeredBlocked,
                CONTEXT_TRIGGERED_BLOCKED_LIMIT,
            ),
            queued_runnable: select(
                &|item| item.candidate_class == WorkItemCandidateClass::QueuedRunnable,
                CONTEXT_QUEUED_RUNNABLE_LIMIT,
            ),
            yielded: select(
                &|item| item.candidate_class == WorkItemCandidateClass::Yielded,
                CONTEXT_YIELDED_LIMIT,
            ),
            waiting_for_operator: select(
                &|item| item.candidate_class == WorkItemCandidateClass::WaitingForOperator,
                CONTEXT_WAITING_FOR_OPERATOR_LIMIT,
            ),
            waiting_on_tasks: select(
                &|item| {
                    item.candidate_class == WorkItemCandidateClass::Blocked
                        && item.scheduling_state == WorkItemSchedulingState::WaitingTask
                },
                CONTEXT_WAITING_ON_TASKS_LIMIT,
            ),
            blocked: select(
                &|item| {
                    item.candidate_class == WorkItemCandidateClass::Blocked
                        && item.scheduling_state != WorkItemSchedulingState::WaitingTask
                },
                CONTEXT_BLOCKED_LIMIT,
            ),
            completing: select(
                &|item| item.candidate_class == WorkItemCandidateClass::Completing,
                CONTEXT_COMPLETING_LIMIT,
            ),
            completed_recent: select(
                &|item| item.candidate_class == WorkItemCandidateClass::CompletedRecent,
                CONTEXT_COMPLETED_RECENT_LIMIT,
            ),
        }
    }
}
