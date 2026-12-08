use std::slice::Iter;

use chrono::{TimeZone, Utc};
use holon_domain::{AgentStatus, WorkItemRecord};
use holon_scheduler::{activation::ActivationFacts, SchedulerFacts};

pub fn facts(queued: &[WorkItemRecord]) -> SchedulerFacts<'_, Iter<'_, WorkItemRecord>> {
    SchedulerFacts {
        now: Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
        agent_id: "default",
        status: AgentStatus::AwakeIdle,
        queue_len: 0,
        has_interrupted_replay: false,
        active_run_id: None,
        turn_in_progress: false,
        current_work_item: None,
        current_work_item_scheduling_state: None,
        queued_runnable_work_items: queued.iter(),
        active_waiting_intents: 0,
        active_agent_waiting_intents: 0,
        active_timers: 0,
        waiting_work_item: None,
        waiting_work_item_scheduling_state: None,
        activation: ActivationFacts {
            activation_waits: &[],
            canonical_work_states: None,
        },
    }
}
