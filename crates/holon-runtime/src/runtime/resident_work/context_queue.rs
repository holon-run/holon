use super::*;
use crate::work_item_scheduling::{
    compare_queue_work_rank, derive_borrowed_queue_work_item_scheduling, queue_work_rank,
    ContextWorkQueue, QueueWorkRank, WorkItemCandidateClass, WorkItemSchedulingProjection,
};
use holon_context::render::work_items::{
    CONTEXT_BLOCKED_LIMIT, CONTEXT_COMPLETED_RECENT_LIMIT, CONTEXT_COMPLETING_LIMIT,
    CONTEXT_QUEUED_RUNNABLE_LIMIT, CONTEXT_TRIGGERED_BLOCKED_LIMIT,
    CONTEXT_WAITING_FOR_OPERATOR_LIMIT, CONTEXT_WAITING_ON_TASKS_LIMIT, CONTEXT_YIELDED_LIMIT,
};

impl CapturedWork {
    pub(crate) fn context_work_queue(
        &self,
        state: &AgentState,
        triggers: &[ExternalTriggerRecord],
    ) -> Result<ContextWorkQueue> {
        let ranked = self.queue_work_ranks(state, triggers)?;
        let materialize =
            |rank: &QueueWorkRank<'_>| self.materialize_queue_work(state, triggers, rank.work_item);
        let select_by = |predicate: &dyn Fn(&QueueWorkRank<'_>) -> bool,
                         limit|
         -> Result<Vec<WorkItemSchedulingProjection>> {
            let rows = ranked.iter().filter(|rank| predicate(rank)).take(limit);
            let mut selected = context_slots(rows.clone().count())?;
            for rank in rows {
                selected.push(materialize(rank)?);
            }
            Ok(selected)
        };
        Ok(ContextWorkQueue {
            current: ranked
                .iter()
                .find(|rank| {
                    rank.work_item.state == WorkItemState::Open
                        && state.current_work_item_id.as_deref() == Some(rank.work_item.id.as_str())
                })
                .map(|rank| clone_queue_work_record(rank.work_item))
                .transpose()?,
            current_runnable: ranked
                .iter()
                .find(|rank| rank.candidate_class == WorkItemCandidateClass::CurrentRunnable)
                .map(materialize)
                .transpose()?,
            triggered_blocked: select_by(
                &|rank| rank.candidate_class == WorkItemCandidateClass::TriggeredBlocked,
                CONTEXT_TRIGGERED_BLOCKED_LIMIT,
            )?,
            queued_runnable: select_by(
                &|rank| rank.candidate_class == WorkItemCandidateClass::QueuedRunnable,
                CONTEXT_QUEUED_RUNNABLE_LIMIT,
            )?,
            yielded: select_by(
                &|rank| rank.candidate_class == WorkItemCandidateClass::Yielded,
                CONTEXT_YIELDED_LIMIT,
            )?,
            waiting_for_operator: select_by(
                &|rank| rank.candidate_class == WorkItemCandidateClass::WaitingForOperator,
                CONTEXT_WAITING_FOR_OPERATOR_LIMIT,
            )?,
            waiting_on_tasks: select_by(
                &|rank| {
                    rank.candidate_class == WorkItemCandidateClass::Blocked
                        && rank.scheduling_state
                            == crate::types::WorkItemSchedulingState::WaitingTask
                },
                CONTEXT_WAITING_ON_TASKS_LIMIT,
            )?,
            blocked: select_by(
                &|rank| {
                    rank.candidate_class == WorkItemCandidateClass::Blocked
                        && rank.scheduling_state
                            != crate::types::WorkItemSchedulingState::WaitingTask
                },
                CONTEXT_BLOCKED_LIMIT,
            )?,
            completing: select_by(
                &|rank| rank.candidate_class == WorkItemCandidateClass::Completing,
                CONTEXT_COMPLETING_LIMIT,
            )?,
            completed_recent: select_by(
                &|rank| rank.candidate_class == WorkItemCandidateClass::CompletedRecent,
                CONTEXT_COMPLETED_RECENT_LIMIT,
            )?,
        })
    }

    pub(crate) fn queue_work_ranks<'a>(
        &'a self,
        state: &AgentState,
        triggers: &[ExternalTriggerRecord],
    ) -> Result<Vec<QueueWorkRank<'a>>> {
        self.queue_work_ranks_with_filter(state, triggers, false)
    }

    pub(crate) fn active_state_work_ranks<'a>(
        &'a self,
        state: &AgentState,
        triggers: &[ExternalTriggerRecord],
    ) -> Result<Vec<QueueWorkRank<'a>>> {
        self.queue_work_ranks_with_filter(state, triggers, true)
    }

    fn queue_work_ranks_with_filter<'a>(
        &'a self,
        state: &AgentState,
        triggers: &[ExternalTriggerRecord],
        active_only: bool,
    ) -> Result<Vec<QueueWorkRank<'a>>> {
        ensure!(
            state.id == self.scope.agent_id,
            "Work projection State scope mismatch"
        );
        if !self.live_complete {
            return Err(WorkReadError::IncompleteLive.into());
        }
        if !active_only && self.nonopen.limit < WORK_NONOPEN_WINDOW && !self.nonopen.is_exhaustive {
            return Err(WorkReadError::WindowExpansion {
                requested: WORK_NONOPEN_WINDOW,
                prepared: self.nonopen.limit,
            }
            .into());
        }
        if let Some(id) = &state.current_work_item_id {
            self.lookup(&WorkKey::new(WorkFamily::Work, id))?;
        }
        ensure!(
            triggers
                .iter()
                .all(|trigger| trigger.target_agent_id == self.scope.agent_id),
            "Work trigger adapter scope mismatch"
        );
        let displayed = if active_only {
            None
        } else {
            Some(queue_displayed_work_ids(self)?)
        };
        let works = self
            .records
            .iter()
            .filter_map(|evidence| match &evidence.record {
                CanonicalWorkRecord::Work(work)
                    if displayed
                        .as_ref()
                        .map_or(work.state != WorkItemState::Completed, |ids| {
                            ids.binary_search(&work.id.as_str()).is_ok()
                        }) =>
                {
                    Some(work)
                }
                _ => None,
            });
        let active_waits = self.queue_active_waits();
        let mut waits = context_slots(active_waits.clone().count())?;
        waits.extend(active_waits);
        let yielded = |id: &str| {
            self.records.iter().any(|evidence| {
                matches!(&evidence.record, CanonicalWorkRecord::Frame(frame)
                    if self.active_frame_ids.contains(&frame.id)
                        && frame.suspended_work_item_id == id)
            })
        };
        let delivery = |id: &str| {
            triggers
                .iter()
                .filter(|trigger| {
                    trigger.external_trigger_id == id
                        && trigger.status == crate::types::ExternalTriggerStatus::Active
                })
                .filter_map(|trigger| trigger.last_delivered_at)
                .max()
        };
        // Rank the complete qualified inventory without owning its bodies.
        let mut ranked = context_slots(works.clone().count())?;
        for work in works {
            ranked.push(queue_work_rank(
                work,
                state.current_work_item_id.as_deref() == Some(work.id.as_str()),
                work.state == WorkItemState::Open && yielded(&work.id),
                waits.iter().copied(),
                &delivery,
            ));
        }
        ranked.sort_unstable_by(compare_queue_work_rank);
        Ok(ranked)
    }

    pub(super) fn queue_active_waits(&self) -> impl Iterator<Item = &WaitConditionRecord> + Clone {
        self.records.iter().filter_map(|evidence| {
            let CanonicalWorkRecord::Wait(wait) = &evidence.record else {
                return None;
            };
            (self.unresolved_wait_ids.contains(&wait.id)
                && wait.status == WaitConditionStatus::Active
                && self.records.iter().any(|evidence| {
                    matches!(&evidence.record, CanonicalWorkRecord::Work(work)
                        if work.state == WorkItemState::Open
                            && wait.work_item_id.as_deref() == Some(work.id.as_str()))
                }))
            .then_some(wait)
        })
    }

    pub(super) fn materialize_queue_work(
        &self,
        state: &AgentState,
        triggers: &[ExternalTriggerRecord],
        work: &WorkItemRecord,
    ) -> Result<WorkItemSchedulingProjection> {
        let yielded = work.state == WorkItemState::Open
            && self.records.iter().any(|evidence| {
                matches!(&evidence.record, CanonicalWorkRecord::Frame(frame)
                    if self.active_frame_ids.contains(&frame.id)
                        && frame.suspended_work_item_id == work.id)
            });
        derive_borrowed_queue_work_item_scheduling(
            clone_queue_work_record(work)?,
            state.current_work_item_id.as_deref() == Some(work.id.as_str()),
            yielded,
            self.queue_active_waits(),
            &|id| {
                triggers
                    .iter()
                    .filter(|trigger| {
                        trigger.external_trigger_id == id
                            && trigger.status == crate::types::ExternalTriggerStatus::Active
                    })
                    .filter_map(|trigger| trigger.last_delivered_at)
                    .max()
            },
        )
    }
}

pub(super) fn context_slots<T>(count: usize) -> Result<Vec<T>> {
    let mut slots = Vec::new();
    slots
        .try_reserve_exact(count)
        .map_err(|_| std::io::Error::other("ResourceExhausted: context queue allocation"))?;
    Ok(slots)
}
