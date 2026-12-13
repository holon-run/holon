//! Canonical WorkItem records and lifecycle values.

use std::{collections::BTreeMap, path::PathBuf};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids;
use crate::workspace_identity::{agent_home_workspace_id, AGENT_HOME_WORKSPACE_ID};

fn default_agent_home_workspace_id() -> String {
    AGENT_HOME_WORKSPACE_ID.to_string()
}

fn default_work_item_revision() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemState {
    Open,
    Completing,
    Completed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemPlanStatus {
    Draft,
    Ready,
    NeedsInput,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemReadiness {
    Runnable,
    Yielded,
    WaitingForOperator,
    Blocked,
    Completing,
    Completed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemSchedulingState {
    Runnable,
    YieldedToWorkItem,
    WaitingOperator,
    WaitingTask,
    WaitingExternal,
    WaitingTimer,
    WaitingSystem,
    Blocked,
    Completing,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkItemPlanArtifact {
    #[serde(default)]
    pub owner_agent_id: String,
    #[serde(default = "default_agent_home_workspace_id")]
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_alias: Option<String>,
    #[serde(default)]
    pub relative_path: PathBuf,
    pub path: PathBuf,
    pub hash: String,
    pub bytes: u64,
    pub updated_at: DateTime<Utc>,
    pub preview: String,
    pub preview_complete: bool,
}

#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemRefKind {
    File,
    ToolExecution,
    Issue,
    Pr,
    Url,
    Memory,
    Task,
    Wait,
    Workspace,
    Other,
}

#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemRefStatus {
    Active,
    Resolved,
    Stale,
    Archived,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkItemRef {
    pub kind: WorkItemRefKind,
    #[serde(rename = "ref")]
    pub ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub reason: String,
    pub status: WorkItemRefStatus,
    pub last_seen_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub metadata: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct TodoItem {
    pub text: String,
    pub state: TodoItemState,
}

pub const MAX_ACTIVE_WORK_REFS: usize = 12;

pub fn merge_work_refs(existing: &[WorkItemRef], additions: Vec<WorkItemRef>) -> Vec<WorkItemRef> {
    let mut merged = BTreeMap::<(WorkItemRefKind, String), WorkItemRef>::new();
    for work_ref in existing.iter().chain(additions.iter()) {
        if work_ref.ref_id.trim().is_empty() {
            continue;
        }
        let key = (work_ref.kind, work_ref.ref_id.clone());
        merged
            .entry(key)
            .and_modify(|existing| {
                if work_ref.last_seen_at >= existing.last_seen_at {
                    let title = work_ref.title.clone().or_else(|| existing.title.clone());
                    let source_ref = work_ref
                        .source_ref
                        .clone()
                        .or_else(|| existing.source_ref.clone());
                    let mut metadata = existing.metadata.clone();
                    metadata.extend(work_ref.metadata.clone());
                    let material_changed = existing.title != title
                        || existing.reason != work_ref.reason
                        || existing.status != work_ref.status
                        || existing.source_ref != source_ref
                        || existing.metadata != metadata;
                    if material_changed {
                        existing.title = title;
                        existing.reason = work_ref.reason.clone();
                        existing.status = work_ref.status;
                        existing.last_seen_at = work_ref.last_seen_at;
                        existing.source_ref = source_ref;
                        existing.metadata = metadata;
                    }
                }
            })
            .or_insert_with(|| work_ref.clone());
    }

    let mut refs = merged.into_values().collect::<Vec<_>>();
    refs.sort_by(|left, right| {
        ref_status_rank(left.status)
            .cmp(&ref_status_rank(right.status))
            .then_with(|| right.last_seen_at.cmp(&left.last_seen_at))
            .then_with(|| left.kind.cmp(&right.kind))
            .then_with(|| left.ref_id.cmp(&right.ref_id))
    });

    let mut active_seen = 0usize;
    refs.into_iter()
        .filter(|work_ref| {
            if work_ref.status != WorkItemRefStatus::Active {
                return true;
            }
            active_seen += 1;
            active_seen <= MAX_ACTIVE_WORK_REFS
        })
        .collect()
}

fn ref_status_rank(status: WorkItemRefStatus) -> u8 {
    match status {
        WorkItemRefStatus::Active => 0,
        WorkItemRefStatus::Stale => 1,
        WorkItemRefStatus::Resolved => 2,
        WorkItemRefStatus::Archived => 3,
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TodoItemState {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompletionReportRequirement {
    Required,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompletionReportState {
    Pending,
    Bound,
    Missing,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkItemCompletionIntent {
    pub work_item_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_activation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_turn_id: Option<String>,
    pub expected_work_revision: u64,
    pub report_requirement: CompletionReportRequirement,
    pub report_state: CompletionReportState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_brief_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkItemRecord {
    pub id: String,
    #[serde(alias = "session_id")]
    pub agent_id: String,
    #[serde(default = "default_agent_home_workspace_id")]
    pub workspace_id: String,
    #[serde(default = "default_work_item_revision")]
    pub revision: u64,
    pub objective: String,
    pub state: WorkItemState,
    pub plan_status: WorkItemPlanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_artifact: Option<WorkItemPlanArtifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todo_list: Vec<TodoItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work_refs: Vec<WorkItemRef>,
    /// Descriptive note; never used as a scheduling gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<String>,
    /// Stable entry timestamp of the current manual park (`blocked_by` set or
    /// `plan_status == NeedsInput`). Stamped on entering the park and cleared
    /// when leaving it, so attention `since` stays stable across unrelated
    /// objective/todo edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_at: Option<DateTime<Utc>>,
    /// Historical wait-derived blocker metadata. New waits do not write it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by_wait_id: Option<String>,
    /// Historical blocker recheck deadline; no longer scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck_consumed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_brief_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_intent: Option<WorkItemCompletionIntent>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

impl WorkItemRecord {
    pub fn new(
        agent_id: impl Into<String>,
        objective: impl Into<String>,
        state: WorkItemState,
    ) -> Self {
        let now = Utc::now();
        let agent_id = agent_id.into();
        Self {
            id: ids::work_item_id(),
            workspace_id: agent_home_workspace_id(&agent_id),
            agent_id,
            revision: 1,
            objective: objective.into(),
            state,
            plan_status: WorkItemPlanStatus::Draft,
            plan_artifact: None,
            todo_list: Vec::new(),
            work_refs: Vec::new(),
            blocked_by: None,
            parked_at: None,
            blocked_by_wait_id: None,
            recheck_at: None,
            recheck_consumed_at: None,
            result_brief_id: None,
            result_summary: None,
            completion_intent: None,
            created_at: now,
            updated_at: now,
            turn_id: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemContinuationReturnPolicy {
    OnCompleted,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemContinuationState {
    Active,
    Resumed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkItemContinuationFrame {
    pub id: String,
    pub agent_id: String,
    pub suspended_work_item_id: String,
    pub active_work_item_id: String,
    pub return_policy: WorkItemContinuationReturnPolicy,
    pub state: WorkItemContinuationState,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

impl WorkItemContinuationFrame {
    pub fn new_on_completed(
        agent_id: impl Into<String>,
        suspended_work_item_id: impl Into<String>,
        active_work_item_id: impl Into<String>,
        turn_id: Option<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: ids::work_item_continuation_id(),
            agent_id: agent_id.into(),
            suspended_work_item_id: suspended_work_item_id.into(),
            active_work_item_id: active_work_item_id.into(),
            return_policy: WorkItemContinuationReturnPolicy::OnCompleted,
            state: WorkItemContinuationState::Active,
            created_at: now,
            updated_at: now,
            resolved_at: None,
            cancelled_at: None,
            resolution_reason: None,
            turn_id,
        }
    }

    pub fn resume(mut self, reason: impl Into<String>) -> Self {
        let now = Utc::now();
        self.state = WorkItemContinuationState::Resumed;
        self.updated_at = now;
        self.resolved_at = Some(now);
        self.cancelled_at = None;
        self.resolution_reason = Some(reason.into());
        self
    }

    pub fn cancel(mut self, reason: impl Into<String>) -> Self {
        let now = Utc::now();
        self.state = WorkItemContinuationState::Cancelled;
        self.updated_at = now;
        self.cancelled_at = Some(now);
        self.resolved_at = None;
        self.resolution_reason = Some(reason.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemDelegationState {
    Open,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkItemDelegationRecord {
    pub delegation_id: String,
    pub parent_agent_id: String,
    pub parent_work_item_id: String,
    pub child_agent_id: String,
    pub child_work_item_id: String,
    pub state: WorkItemDelegationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl WorkItemDelegationRecord {
    pub fn new(
        parent_agent_id: impl Into<String>,
        parent_work_item_id: impl Into<String>,
        child_agent_id: impl Into<String>,
        child_work_item_id: impl Into<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            delegation_id: ids::work_item_delegation_id(),
            parent_agent_id: parent_agent_id.into(),
            parent_work_item_id: parent_work_item_id.into(),
            child_agent_id: child_agent_id.into(),
            child_work_item_id: child_work_item_id.into(),
            state: WorkItemDelegationState::Open,
            result_summary: None,
            created_at: now,
            updated_at: now,
        }
    }
}

impl WorkItemRecord {
    pub fn readiness(&self) -> WorkItemReadiness {
        readiness_for_scheduling_state(self.record_scheduling_state())
    }

    pub fn is_runnable(&self) -> bool {
        self.readiness() == WorkItemReadiness::Runnable
    }

    pub fn is_waiting_for_operator(&self) -> bool {
        self.readiness() == WorkItemReadiness::WaitingForOperator
    }

    pub fn record_scheduling_state(&self) -> WorkItemSchedulingState {
        match self.state {
            WorkItemState::Completed => WorkItemSchedulingState::Completed,
            WorkItemState::Completing => WorkItemSchedulingState::Completing,
            WorkItemState::Open if self.plan_status == WorkItemPlanStatus::NeedsInput => {
                WorkItemSchedulingState::WaitingOperator
            }
            WorkItemState::Open => WorkItemSchedulingState::Runnable,
        }
    }
}

pub fn readiness_for_scheduling_state(state: WorkItemSchedulingState) -> WorkItemReadiness {
    match state {
        WorkItemSchedulingState::Runnable => WorkItemReadiness::Runnable,
        WorkItemSchedulingState::YieldedToWorkItem => WorkItemReadiness::Yielded,
        WorkItemSchedulingState::WaitingOperator => WorkItemReadiness::WaitingForOperator,
        WorkItemSchedulingState::WaitingTask
        | WorkItemSchedulingState::WaitingExternal
        | WorkItemSchedulingState::WaitingTimer
        | WorkItemSchedulingState::WaitingSystem
        | WorkItemSchedulingState::Blocked => WorkItemReadiness::Blocked,
        WorkItemSchedulingState::Completing => WorkItemReadiness::Completing,
        WorkItemSchedulingState::Completed => WorkItemReadiness::Completed,
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct WorkItemFocusTransitionWarning {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct WorkItemFocusTransition {
    pub previous_work_item_id: Option<String>,
    pub current_work_item_id: String,
    pub reason: Option<String>,
    pub previous_readiness: Option<WorkItemReadiness>,
    pub current_readiness: WorkItemReadiness,
    pub switch_kind: String,
    pub terminal_transition: bool,
    pub current_focus_mode: String,
    pub blocker_cleared: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancelled_wait_condition_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<WorkItemFocusTransitionWarning>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct WorkItemContinuationSummary {
    pub frame_id: String,
    pub suspended_work_item_id: String,
    pub active_work_item_id: String,
    pub return_policy: WorkItemContinuationReturnPolicy,
    pub reason: String,
}
