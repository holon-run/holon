//! Scheduler decisions and proposals over facts captured by the caller.

use chrono::{DateTime, Utc};
use holon_domain::{AgentStatus, WorkItemRecord, WorkItemSchedulingState};

pub mod activation;
pub mod decision;
pub mod selection;

/// Borrow the queue and wait bodies from one captured scheduling observation.
/// The caller retains the snapshot and applies execution authority at dispatch.
pub struct SchedulerFacts<'a, QueuedWork> {
    pub now: DateTime<Utc>,
    pub agent_id: &'a str,
    pub status: AgentStatus,
    pub queue_len: usize,
    pub has_interrupted_replay: bool,
    pub active_run_id: Option<&'a str>,
    pub turn_in_progress: bool,
    pub current_work_item: Option<&'a WorkItemRecord>,
    pub current_work_item_scheduling_state: Option<WorkItemSchedulingState>,
    pub queued_runnable_work_items: QueuedWork,
    pub active_waiting_intents: usize,
    pub active_agent_waiting_intents: usize,
    pub active_timers: usize,
    pub waiting_work_item: Option<&'a WorkItemRecord>,
    pub waiting_work_item_scheduling_state: Option<WorkItemSchedulingState>,
    pub activation: activation::ActivationFacts<'a>,
}
