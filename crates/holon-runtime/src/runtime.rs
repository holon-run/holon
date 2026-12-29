mod acp;
pub(crate) use acp::{probe_acp_profile_models, AcpDriverBinding};
pub(crate) mod acp_model;
pub(crate) mod acp_model_cache;
pub(crate) mod workspace_git_cache;
#[cfg(all(test, holon_lib_test_shard = "a"))]
pub(crate) use acp::real_agy_smoke::Observation as AcpSmokeObservation;
pub use acp::AcpInteractionOutcome;
pub use acp_model::{
    AcpModelFieldUpdate, AcpModelRefreshError, AcpModelRefreshOutcome, AcpModelRequestPatch,
    AcpModelRequestUpdateError,
};
pub use acp_model_cache::AcpModelDiscoveryCache;
mod agent_message_delivery;
mod agent_services;
mod bootstrap;
mod callback;
#[path = "runtime/child_task_producer_actor.rs"]
mod child_task_producer_actor;
#[cfg(test)]
mod child_task_producer_tests;
mod child_task_terminal;
mod clock;
mod closure;
pub(crate) use child_task_producer_actor::{
    execute_original_child_terminal, OriginalChildTerminalRead,
};
#[cfg(test)]
pub(crate) use child_task_producer_tests::{
    child_observer_domains_for_test, continue_child_monitor_for_test,
    prepare_child_observer_for_test, register_child_monitor_for_test, write_child_task_for_test,
};
pub(crate) use child_task_terminal::{
    FrozenChildTaskRunning, FrozenChildTaskTerminal, OriginalChildSpawnNoStart,
    OriginalChildTaskProducer,
};

mod command_task;
mod context_recovery;
pub(crate) use command_task::{
    execute_original_command_terminal, FrozenCommandTaskTerminal, OriginalCommandTaskProducer,
    OriginalCommandTerminalRead,
};
pub(crate) use state_mutation::{
    attach_original_child_memory_to_owner, attach_original_command_terminal_memory_to_owner,
};
pub(crate) mod completion_sources;
mod context_capture;
mod control;
mod task_status_metadata;
pub(crate) use task_status_metadata::{
    execute_original_control_metadata, select_original_control_status_head,
    OriginalControlMetadataCapsule, TaskStatusMetadataRead,
};
mod control_cancellation;
#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod control_task_generation_tests;
pub(crate) use control_cancellation::RetiredProducerExit;
pub(crate) use holon_domain::task_generation;
pub(crate) mod agent_list_projection;
mod agent_summary_read;
mod control_entry;
pub(crate) use control_entry::queued_control_action;
pub(crate) mod control_reconcile;
pub(crate) mod control_recovery;
#[doc(hidden)]
pub mod decision_models;
#[doc(hidden)]
pub mod decision_openai;
mod delivery;
pub(crate) mod ended_dispatch;
pub(crate) mod episode_recovery;
pub(crate) mod execution_admission;
mod failure;
pub(crate) mod force_delete_gate;
pub(crate) mod input_consumption;
pub mod input_evidence_budget;
mod input_preparation;
pub(crate) mod input_recovery;
pub(crate) mod join_once;
mod lifecycle;
pub(crate) mod live_input_consumption;
mod media;
mod operator_state;
pub(crate) use agent_summary_read::active_trigger_summaries;
pub use agent_summary_read::OwnedAgentSummaryRead;
pub(crate) use operator_state::StateProjectionMaterial;
mod message_dispatch;
#[doc(hidden)]
pub mod mutation_owner;
pub(crate) mod mutation_witness;
mod operator;
mod operator_dispatch;
mod provider_admission;
mod provider_cooldown_wait;
pub(crate) mod provider_recovery;
mod provider_turn;
#[cfg(feature = "recovery-acceptance")]
mod recovery_acceptance;
mod repair;
pub mod resident_input_evidence;
pub(crate) mod resident_scheduling;
pub(crate) mod resource_observation;
mod resource_refresh;
#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod resource_runtime_tests;
mod scheduling_output;
pub(crate) mod versioned_domain;
pub use scheduling_output::{
    ExternalTriggerRecordLoan, OwnedExternalTriggersRead, OwnedTimerRead, OwnedTimersRead,
    TimerRecordLoan,
};
mod scheduling_reads;
mod timer_mutation_reads;
mod timer_producer_reads;
mod trigger_decision_reads;
#[cfg(test)]
pub(crate) use scheduling_output::project_selected_scheduling_records;
pub(crate) use scheduling_output::{
    project_cold_scheduling_records, project_state_scheduling_records, SchedulingReadMaterial,
};
#[cfg(any(test, feature = "http-test-support"))]
pub use state_mutation::PostCommitProjectionFault;
pub(crate) use state_mutation::{derive_scheduler_read, ColdSchedulerFacts, SchedulerReadDomains};
pub use state_mutation::{
    DerivedPublicationDomain, RuntimeMutationIdentityRetired, StateMutationCommitCertainty,
    StateMutationFailurePhase, StateMutationPostCommitError, StateMutationReconcileUnknownError,
};
pub(crate) use task_reads::scheduler_task_request;
mod inbox_wake;
pub(crate) mod resident_state;
#[doc(hidden)]
pub mod resident_task;
#[doc(hidden)]
pub mod resident_work;
pub(crate) mod scheduler;
mod scheduler_acceptance;
mod scheduler_audit;
mod scheduler_continuation;
pub(crate) mod scheduler_executor;
mod scoped_projection;
pub(crate) mod started_dispatch;
pub(crate) mod state_mutation;
pub(crate) use state_mutation::{
    attach_task_stop_phase_memory_to_original_owner, RuntimeMutationFacts,
};
mod subagent;
mod task_monitor_read;
pub(crate) mod task_reads;
pub(crate) use task_monitor_read::{ChildMonitorRead, TaskParentTurnRead, TaskParentTurnSession};
pub(crate) mod current_queries;
mod input_query_roles;
pub(crate) mod task_queries;
mod task_result_recovery;
mod task_result_routing;
mod task_state_reducer;
pub(crate) use scheduler::apply_message_wake_projection as original_task_message_wake_projection;
pub(crate) use task_result_routing::AcceptedTaskResultSource;
pub(crate) use task_state_reducer::TaskTransitionRetryExhausted;
pub(crate) use task_state_reducer::{
    is_terminal_task_status as original_task_status_is_terminal,
    should_ignore_task_update_ref as original_task_update_is_ignored,
    stable_terminal_task_event_id as original_terminal_task_event_id,
};
mod task_stop_effects;
#[cfg(test)]
mod task_stop_finished_fixture;
pub(crate) use task_stop_effects::FinishedOriginalTaskStopAttempt;
mod task_stop_cold;
#[path = "runtime/task_stop_current.rs"]
mod task_stop_current;
mod task_stop_worker;
pub(crate) use task_stop_cold::continue_original_task_stop_metadata;
mod task_stop_intent;
pub(crate) mod task_stop_join;
mod task_supervisor;
mod tasks;
pub(crate) use tasks::queued_task_status_protocol_is_valid;
pub(crate) use tasks::{RunOnceTaskOutputRetention, RunOnceTaskOutputs};
#[cfg(test)]
mod test_util;
mod turn;
mod unsettled_claim;
mod waiting;
mod work_reads;
pub use work_reads::OwnedWorkItemsRead;
mod task_worktree_completion;
pub(crate) mod task_worktree_handoff;
mod task_worktree_settlement_lock;
pub(crate) mod workspace;
pub(crate) mod workspace_control;
pub(crate) mod workspace_recovery;
mod worktree;
pub(crate) mod worktree_evidence;
#[cfg(test)]
pub(crate) use worktree::cleanup_completion_worktree_for_test;
pub(crate) use worktree::{
    cleanup_frozen_worktree, FrozenWorktreeCleanup, ObservedWorktreeCleanup,
    TaskOwnedWorktreeCleanupStatus,
};

pub(crate) use agent_message_delivery::legacy_cross_agent_caller_bindings_match;
#[cfg(test)]
pub(crate) use agent_message_delivery::{
    enable_delivery_checkpoint, release_delivery_checkpoint, wait_for_delivery_checkpoint,
};
pub use agent_message_delivery::{
    AgentMessageDeliveryService, MaterializedPromptAttachment, PreparedAgentMessageDelivery,
};
pub(crate) use closure::runtime_error_active;
pub(crate) use lifecycle::build_child_agent_observability_with_active_tasks;
pub(crate) use lifecycle::LightweightAgentStateProjection;
pub(crate) use repair::is_wake_only_message;
pub use repair::{
    SchedulerRepairInspection, SchedulerRepairOperation, SchedulerRepairRequest,
    SchedulerRepairResult,
};
// Workspace control selectors shared with the HTTP control plane and CLI
// (#5425). The module itself stays crate-private; only the selector and
// policy types are part of the public runtime surface.
pub(crate) use scheduler::include_scheduler_brief_window;
pub(crate) use scheduler::is_terminal_task_status;
pub(crate) use scheduler::{SchedulerAgentSnapshot, SchedulerObservations, SchedulerProjection};
pub use scheduler_acceptance::{
    seed_scheduler_restart_fixture, seed_scheduler_terminal_recovery_fixture,
    SchedulerIngressAdmissionRestartFixture, SchedulerTerminalRecoveryFixture,
};
pub use tasks::{
    PickedWorkItem, WorkItemContinuationSummary, WorkItemFocusTransition,
    WorkItemFocusTransitionWarning,
};
#[cfg(any(test, feature = "http-test-support"))]
pub use waiting::TimerCreationFault;
pub(crate) use waiting::{
    PrepareWaitForOutcome, PreparedWaitForSettlement, WaitForBriefPublicationScope,
    WaitForContinuation, WaitForRegistrationOutcome, WaitForScope, WaitForWakeKind,
    TIMER_RANGE_INTERVAL,
};
pub use waiting::{TimerCreationPostCommitError, TimerCreationPostCommitStage};
pub use workspace_control::{
    ExistingWorktreePolicy, WorkspaceSwitchAccessRequest, WorkspaceSwitchTarget,
    WorktreeBranchPolicy,
};
pub(crate) use worktree::format_worktree_task_summary;

#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use arc_swap::{ArcSwap, ArcSwapOption};
use bootstrap::ConfigSnapshot;
pub(crate) use bootstrap::{
    append_unloaded_audit_event, AgentConstructorQuarantine, AgentLocalMissingStart,
    AgentRecoveryConstructorQuarantine, AgentStartupQuarantine, AgentStartupQuarantineKind,
    ViewImageCandidateFailureStatus, VIEW_IMAGE_PROTOCOL_FAILURE_THRESHOLD,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex, Notify, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

#[cfg(test)]
use crate::provider::{ConversationMessage, ProviderTurnRequest};
#[cfg(test)]
use crate::runtime_error::{RuntimeError, RuntimeErrorDomain};
use crate::{
    agent_memory::load_agent_memory,
    agent_template::discover_agent_templates_catalog,
    agents_md::load_agents_md,
    brief,
    config::{ModelRouteRef, RuntimeModelCatalog},
    context::ContextConfig,
    host::RuntimeHostBridge,
    ingress::WakeDisposition,
    memory::refresh_working_memory,
    prompt::{build_effective_prompt_with_apply_patch_surface, EffectivePrompt},
    provider::{
        provider_attempt_timeline, AgentProvider, ModelBlock, ProviderNativeWebSearchKind,
        ProviderNativeWebSearchRequest,
    },
    queue::RuntimeQueue,
    runtime_db::{
        transitions::{
            PostCommitWarning, TransitionApplyResult, TransitionCommit, TransitionFaultPoint,
        },
        RuntimeDb,
    },
    runtime_error::describe_runtime_error,
    runtime_event::RuntimeEventKind,
    skills::{
        effective_skill_root_registrations, find_skill_by_entrypoint, find_skill_by_script_path,
        skills_runtime_view_from_catalog, SkillVisibility,
    },
    storage::{to_json_value, AppStorage, PollActivityMarker},
    system::{
        EffectiveExecution, ExecutionProfile, ExecutionScopeKind, ExecutionSnapshot, LocalSystem,
        WorkspaceAccessMode, WorkspaceProjectionKind, WorkspaceView,
    },
    tool::{ToolRegistry, ToolResult},
    types::{
        brief_created_event_for, ActiveWorkspaceEntry, AdmissionContext, AgentIdentityView,
        AgentKind, AgentListModelSummary, AgentMessageDeliveryOutcome, AgentMessageDeliveryReceipt,
        AgentMessageDeliveryRecord, AgentModelOverrideAuditEvent, AgentModelSource,
        AgentModelState, AgentState, AgentStateChangedEvent, AgentStatus, AgentSummary, AuditEvent,
        AuthorityClass, BriefCreatedAuditEvent, BriefRecord, CallbackDeliveryMode,
        CallbackDeliveryPayload, CallbackDeliveryResult, CallbackIngressDisposition,
        ClosureDecision, ContinuationResolution, ControlAction, ExecCommandBatchItemStatus,
        ExecCommandBatchResult, ExecutionAdmissionProvenance, ExternalTriggerCapability,
        ExternalTriggerRecord, ExternalTriggerScope, ExternalTriggerStatus, ExternalTriggerSummary,
        MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind,
        MessageLifecycleAuditEvent, MessageOrigin, PendingWakeHint, Priority, QueueEntryRecord,
        QueueEntryStatus, RuntimeFailurePhase, RuntimeFailureSummary, RuntimePosture,
        SkillActivationSource, SkillActivationState, SkillCatalogEntry, SkillLoadReason,
        SkillsRuntimeView, TaskKind, TaskLifecycleAuditEvent, TaskRecord, TaskRecoverySpec,
        TaskStatus, TimerRecord, TimerStatus, ToolExecutionRecord, ToolExecutionStatus,
        TranscriptEntry, TranscriptEntryKind, TurnNoBriefReason, TurnRecord, TurnTerminalKind,
        ViewImageObservation, WaitConditionRecord, WaitConditionStatus, WaitingReason,
        WorkItemExecutionBinding, WorkItemLifecycleAuditEvent, WorkItemRecord, WorkItemState,
        WorkspaceEntry, AGENT_HOME_WORKSPACE_ID,
    },
    web::{WebConfig, WebProviderKind},
};
use command_task::ManagedTaskHandle;
use holon_domain::continuation::{resolve_continuation, ContinuationTrigger};
#[cfg(test)]
use subagent::sanitize_subagent_result;
use turn::LoopControlOptions;

pub(crate) const ENQUEUE_AGENT_STATE_MAX_ATTEMPTS: usize = 3;
const AUTHORITY_BLOCKED_RETRY_SECONDS: i64 = 30;

#[derive(Debug, Clone)]
pub struct WorkItemCompletionReportPromotion {
    pub(super) record: crate::types::WorkItemRecord,
    pub(super) brief_id: String,
    pub(super) continuation_resumed: Option<WorkItemContinuationSummary>,
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedWorkItemCompletion {
    pub(crate) settlement: WorkItemCompletionSettlement,
    pub(crate) record: crate::types::WorkItemRecord,
    pub(crate) brief: crate::types::BriefRecord,
    pub(crate) expected_execution_protocol_state:
        Option<crate::domain::execution_protocol::ExecutionProtocolState>,
    pub(crate) legacy_work_item_execution:
        Option<crate::domain::execution_protocol::WorkItemExecutionRecord>,
    pub(crate) expected_agent_state: crate::types::AgentState,
    pub(crate) committed_agent_state: crate::types::AgentState,
    pub(crate) wait_conditions: Vec<crate::types::WaitConditionRecord>,
    pub(crate) continuation_expectations: Vec<crate::types::WorkItemContinuationFrame>,
    pub(crate) continuations: Vec<crate::types::WorkItemContinuationFrame>,
    pub(crate) continuation_resumed: Option<WorkItemContinuationSummary>,
    continuation_resumes: std::collections::BTreeMap<
        String,
        (
            crate::domain::execution_protocol::WorkItemContinuationResumeSource,
            crate::domain::execution_protocol::WorkItemOutcome,
        ),
    >,
    pub(crate) audit_events: Vec<crate::types::AuditEvent>,
    pub(crate) index_changes: Vec<crate::runtime_db::RuntimeIndexChange>,
    pub(crate) tool_execution: Option<crate::types::ToolExecutionRecord>,
    pub(crate) transcript_entries: Vec<crate::types::TranscriptEntry>,
    pub(crate) plan_preparation: Option<Arc<resource_refresh::WorkPlanPreparation>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkItemCompletionSettlement {
    BoundExecution,
    Detached,
}

#[derive(Debug, Clone)]
pub(crate) enum WorkItemCompletionDispatch {
    Unchanged(crate::types::WorkItemRecord),
    Prepared(PreparedWorkItemCompletion),
}

fn rebase_prepared_completion_agent_state(
    prepared: &PreparedWorkItemCompletion,
    baseline: &AgentState,
) -> Result<AgentState> {
    // Apply the completion-owned fields over the State published at commit
    // time. The transaction validates that State via OCC and checks the Work
    // revision, allowing unrelated State updates after preparation.
    anyhow::ensure!(
        baseline.id == prepared.expected_agent_state.id,
        "completion commit agent identity changed before settlement"
    );
    let committed = &prepared.committed_agent_state;
    let mut state = baseline.clone();
    state.status = committed.status.clone();
    state.current_run_id = committed.current_run_id.clone();
    state.last_brief_at = committed.last_brief_at;
    state.current_work_item_id = committed.current_work_item_id.clone();
    state.current_turn_work_item_id = committed.current_turn_work_item_id.clone();
    state.current_execution_binding = committed.current_execution_binding.clone();
    Ok(state)
}

fn rebase_committed_agent_state(
    expected: &AgentState,
    committed: &AgentState,
    current: &AgentState,
) -> Result<(AgentState, Vec<String>)> {
    let expected = serde_json::to_value(expected)?;
    let committed = serde_json::to_value(committed)?;
    let mut current = serde_json::to_value(current)?;
    let expected = expected
        .as_object()
        .context("expected agent state did not serialize as an object")?;
    let committed = committed
        .as_object()
        .context("committed agent state did not serialize as an object")?;
    let current_fields = current
        .as_object_mut()
        .context("current agent state did not serialize as an object")?;
    let fields = expected
        .keys()
        .chain(committed.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut conflicts = Vec::new();

    for field in fields {
        let expected_value = expected.get(&field);
        let committed_value = committed.get(&field);
        if committed_value == expected_value {
            continue;
        }
        let current_value = current_fields.get(&field);
        if current_value == expected_value {
            match committed_value {
                Some(value) => {
                    current_fields.insert(field, value.clone());
                }
                None => {
                    current_fields.remove(&field);
                }
            }
        } else if current_value != committed_value {
            conflicts.push(field);
        }
    }

    Ok((serde_json::from_value(current)?, conflicts))
}

fn advance_last_brief_at(
    last_brief_at: &mut Option<DateTime<Utc>>,
    brief_created_at: DateTime<Utc>,
) {
    *last_brief_at =
        Some(last_brief_at.map_or(brief_created_at, |existing| existing.max(brief_created_at)));
}

#[derive(Debug, Clone)]
pub enum WorkItemCompletionReportPromotionOutcome {
    /// Completion changed the WorkItem state, but did not create a new
    /// user-facing report for terminal delivery.
    Unchanged(crate::types::WorkItemRecord),
    /// Completion promoted the assistant's same-round report into the
    /// WorkItem's canonical result brief.
    Promoted(WorkItemCompletionReportPromotion),
}

#[derive(Debug, Clone)]
pub enum WorkItemCompletionAuthority {
    AgentExecution {
        binding: WorkItemExecutionBinding,
        effective_work_item_id: Option<String>,
    },
    Control,
}

impl WorkItemCompletionReportPromotionOutcome {
    pub fn into_record(self) -> crate::types::WorkItemRecord {
        match self {
            Self::Unchanged(record) => record,
            Self::Promoted(promotion) => promotion.record,
        }
    }
}

#[derive(Debug, Clone)]
struct WorktreeSubagentResult {
    text: String,
    worktree_path: PathBuf,
    worktree_branch: String,
    changed_files: Vec<String>,
    failed: bool,
    registration: Option<TaskWorktreeRegistration>,
}

#[derive(Debug, Clone)]
pub struct ManagedWorktreeSeed {
    pub original_cwd: PathBuf,
    pub original_branch: String,
    pub worktree_path: PathBuf,
    pub worktree_branch: String,
    pub(crate) registration: Option<TaskWorktreeRegistration>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct TaskWorktreeRegistration {
    execution_root_id: String,
    generation_token: String,
}

impl ManagedWorktreeSeed {
    pub(crate) fn task_worktree_detail(&self) -> serde_json::Value {
        serde_json::json!({
            "worktree_path": self.worktree_path,
            "worktree_branch": self.worktree_branch,
            "projection_kind": "git_worktree_root",
            "original_cwd": self.original_cwd,
            "original_branch": self.original_branch,
            "registration": self.registration,
        })
    }
}

#[derive(Debug, Clone)]
pub enum InitialWorkspaceBinding {
    Detached,
    Anchor(PathBuf),
    Entry(WorkspaceEntry),
}

impl From<PathBuf> for InitialWorkspaceBinding {
    fn from(value: PathBuf) -> Self {
        Self::Anchor(value)
    }
}

impl From<WorkspaceEntry> for InitialWorkspaceBinding {
    fn from(value: WorkspaceEntry) -> Self {
        Self::Entry(value)
    }
}

impl From<Option<WorkspaceEntry>> for InitialWorkspaceBinding {
    fn from(value: Option<WorkspaceEntry>) -> Self {
        match value {
            Some(value) => Self::Entry(value),
            None => Self::Detached,
        }
    }
}

pub fn agent_model_state_for_catalog(
    model_catalog: &RuntimeModelCatalog,
    base_context_config: &ContextConfig,
    state: &AgentState,
) -> AgentModelState {
    let override_unresolved =
        model_catalog.model_override_unresolved(base_context_config, state.model_override.as_ref());
    let policy_route = if override_unresolved {
        None
    } else {
        state.model_override.as_ref()
    };
    let summary = AgentModelSummarySelection::new(model_catalog.into(), state.into())
        .with_unresolved_override_downgraded(override_unresolved)
        .into_summary();
    model_state_from_summary(
        summary,
        model_catalog.resolved_model_policy(base_context_config, policy_route),
        override_unresolved,
        state.model_override.as_ref(),
    )
}

pub(crate) fn try_agent_model_state_for_catalog(
    model_catalog: &RuntimeModelCatalog,
    base_context_config: &ContextConfig,
    state: &AgentState,
) -> Result<AgentModelState> {
    try_agent_model_state_for_turn_catalog(model_catalog, base_context_config, state, None)
}

pub(crate) fn try_agent_model_state_for_turn_catalog(
    model_catalog: &RuntimeModelCatalog,
    base_context_config: &ContextConfig,
    state: &AgentState,
    fallback_model: Option<&ModelRouteRef>,
) -> Result<AgentModelState> {
    let catalog = model_catalog.into();
    let override_unresolved =
        model_catalog.model_override_unresolved(base_context_config, state.model_override.as_ref());
    let selection = AgentModelSummarySelection::for_turn(catalog, state, fallback_model)
        .with_unresolved_override_downgraded(override_unresolved);
    let effective_service_tier = match selection.service_tier_lookup_route() {
        Some(route) => catalog.try_route_service_tier(route)?,
        None => state.model_override_service_tier,
    };
    let policy_route = if override_unresolved {
        fallback_model
    } else {
        fallback_model.or(state.model_override.as_ref())
    };
    // Last-active is observability, not a new policy request. Only an explicit
    // turn fallback changes the policy's route.
    let policy = model_catalog.try_resolved_model_policy(base_context_config, policy_route)?;
    let summary = selection.into_summary_with_tier(effective_service_tier);
    Ok(model_state_from_summary(
        summary,
        policy,
        override_unresolved,
        state.model_override.as_ref(),
    ))
}

fn model_state_from_summary(
    summary: AgentListModelSummary,
    policy: crate::model_catalog::ResolvedRuntimeModelPolicy,
    override_unresolved: bool,
    requested_override: Option<&ModelRouteRef>,
) -> AgentModelState {
    let requested_model = if override_unresolved {
        requested_override.cloned().or(summary.requested_model)
    } else {
        summary.requested_model
    };
    AgentModelState {
        source: summary.source,
        runtime_default_model: summary.runtime_default_model,
        effective_model: summary.effective_model,
        requested_model,
        active_model: summary.active_model,
        fallback_active: summary.fallback_active,
        effective_fallback_models: summary.effective_fallback_models,
        override_model: summary.override_model,
        override_reasoning_effort: summary.override_reasoning_effort,
        override_service_tier: summary.override_service_tier,
        effective_service_tier: summary.effective_service_tier,
        override_unresolved,
        resolved_policy: policy,
    }
}

#[derive(Debug)]
pub(crate) struct PreparedAgentModelState {
    pub(crate) model: AgentModelState,
}

pub(crate) fn prepare_agent_model_state_for_turn(
    catalog: &RuntimeModelCatalog,
    context: &ContextConfig,
    state: &AgentState,
    fallback: Option<&ModelRouteRef>,
    scope: &resident_input_evidence::InputEvidenceScope,
) -> Result<Arc<PreparedAgentModelState>> {
    anyhow::ensure!(
        state.id == scope.agent_id,
        "turn model belongs to another scope"
    );
    let model = try_agent_model_state_for_turn_catalog(catalog, context, state, fallback)?;
    Ok(Arc::new(PreparedAgentModelState { model }))
}

pub fn agent_model_list_summary_for_catalog(
    model_catalog: &RuntimeModelCatalog,
    state: &AgentState,
) -> AgentListModelSummary {
    AgentModelSummarySelection::new(model_catalog.into(), state.into()).into_summary()
}

pub fn try_agent_model_list_summary_for_catalog<'a>(
    model_catalog: impl Into<crate::config::ModelListCatalog<'a>>,
    state: &AgentState,
) -> Result<AgentListModelSummary> {
    try_agent_model_list_summary_for_fields(model_catalog.into(), state.into())
}

fn try_agent_model_list_summary_for_fields(
    catalog: crate::config::ModelListCatalog<'_>,
    fields: AgentModelSummaryFields<'_>,
) -> Result<AgentListModelSummary> {
    let selection = AgentModelSummarySelection::new(catalog, fields);
    let effective_service_tier = match selection.service_tier_lookup_route() {
        Some(route) => catalog.try_route_service_tier(route)?,
        None => fields.model_override_service_tier,
    };
    Ok(selection.into_summary_with_tier(effective_service_tier))
}

#[derive(Clone, Copy, serde::Serialize)]
struct AgentModelSummaryFields<'a> {
    model_override: Option<&'a ModelRouteRef>,
    model_override_reasoning_effort: Option<&'a str>,
    model_override_service_tier: Option<crate::config::ServiceTier>,
    last_requested_model: Option<&'a ModelRouteRef>,
    last_active_model: Option<&'a ModelRouteRef>,
}

impl<'a> From<&'a AgentState> for AgentModelSummaryFields<'a> {
    fn from(state: &'a AgentState) -> Self {
        Self {
            model_override: state.model_override.as_ref(),
            model_override_reasoning_effort: state.model_override_reasoning_effort.as_deref(),
            model_override_service_tier: state.model_override_service_tier,
            last_requested_model: state.last_requested_model.as_ref(),
            last_active_model: state.last_active_model.as_ref(),
        }
    }
}

struct AgentModelSummarySelection<'a> {
    catalog: crate::config::ModelListCatalog<'a>,
    fields: AgentModelSummaryFields<'a>,
    effective_model: &'a ModelRouteRef,
    active_model: &'a ModelRouteRef,
    turn_fallback: Option<&'a ModelRouteRef>,
}

impl<'a> AgentModelSummarySelection<'a> {
    fn new(
        catalog: crate::config::ModelListCatalog<'a>,
        fields: AgentModelSummaryFields<'a>,
    ) -> Self {
        let effective_model = fields.model_override.unwrap_or(catalog.default_model);
        let active_model = fields
            .last_requested_model
            .filter(|requested| *requested == effective_model)
            .and(fields.last_active_model)
            .unwrap_or(effective_model);
        Self {
            catalog,
            fields,
            effective_model,
            active_model,
            turn_fallback: None,
        }
    }

    fn for_turn(
        catalog: crate::config::ModelListCatalog<'a>,
        state: &'a AgentState,
        fallback: Option<&'a ModelRouteRef>,
    ) -> Self {
        let mut selection = Self::new(catalog, state.into());
        if let Some(fallback) = fallback {
            selection.active_model = fallback;
        }
        selection.turn_fallback = fallback;
        selection
    }

    /// A persisted override that no longer resolves must execute as the default
    /// route instead of the unresolvable one, without hiding what was requested.
    ///
    /// Last-active stays as observed when a turn fallback is present; without
    /// one the agent is simply back on the default route.
    fn with_unresolved_override_downgraded(mut self, override_unresolved: bool) -> Self {
        if !override_unresolved {
            return self;
        }
        let default_model = self.catalog.default_model;
        self.effective_model = default_model;
        if self.turn_fallback.is_none() {
            self.active_model = default_model;
        }
        self
    }

    fn into_summary(self) -> AgentListModelSummary {
        let tier = match self.service_tier_lookup_route() {
            Some(route) => self.catalog.route_service_tier(route),
            None => self.fields.model_override_service_tier,
        };
        self.into_summary_with_tier(tier)
    }

    fn service_tier_lookup_route(&self) -> Option<&ModelRouteRef> {
        if self.active_model != self.effective_model {
            Some(self.active_model)
        } else if self.fields.model_override_service_tier.is_some() {
            None
        } else {
            Some(self.effective_model)
        }
    }

    fn into_summary_with_tier(
        self,
        effective_service_tier: Option<crate::config::ServiceTier>,
    ) -> AgentListModelSummary {
        let Self {
            catalog: model_catalog,
            fields,
            effective_model,
            active_model,
            turn_fallback,
        } = self;
        let fallback_active = active_model != effective_model;
        let fallback_count = model_catalog
            .provider_chain_for_turn_refs(fields.model_override, turn_fallback)
            .skip(1)
            .count();
        let mut fallback_models = Vec::with_capacity(fallback_count);
        fallback_models.extend(
            model_catalog
                .provider_chain_for_turn_refs(fields.model_override, turn_fallback)
                .skip(1)
                .cloned(),
        );
        AgentListModelSummary {
            source: if fields.model_override.is_some() {
                AgentModelSource::AgentOverride
            } else {
                AgentModelSource::RuntimeDefault
            },
            runtime_default_model: model_catalog.default_model.clone(),
            effective_model: effective_model.clone(),
            requested_model: Some(effective_model.clone()),
            active_model: Some(active_model.clone()),
            fallback_active,
            effective_fallback_models: fallback_models,
            override_model: fields.model_override.cloned(),
            override_reasoning_effort: fields.model_override_reasoning_effort.map(str::to_owned),
            override_service_tier: fields.model_override_service_tier,
            effective_service_tier,
        }
    }
}

pub(crate) fn lightweight_agent_list_waiting_reason(agent: &AgentState) -> Option<WaitingReason> {
    match agent.status {
        AgentStatus::AwaitingTask => Some(WaitingReason::AwaitingTaskResult),
        _ => None,
    }
}

/// Cloneable bootstrap outcome. The message stays the original displayed
/// failure; certified local quarantine claims and typed inactive-queue
/// execution-binding conflicts survive to `wait_for_bootstrap`.
#[derive(Clone, Debug)]
struct BootstrapFailure {
    message: String,
    quarantine: Option<AgentStartupQuarantine>,
    conflict: Option<crate::runtime_db::RuntimeStateTransitionConflict>,
    committed_publication:
        Option<state_mutation::committed_publication::CommittedPublicationRequiresPreparation>,
}

#[derive(Clone)]
pub struct RuntimeHandle {
    inner: Arc<RuntimeInner>,
}

struct RuntimeInner {
    identity_incarnation: u64,
    provider_session_id: crate::provider::ProviderSessionId,
    mutation_owner: mutation_owner::MutationOwner,
    input_evidence_budget: input_evidence_budget::InputEvidenceBudgetLedger,
    standalone_related_mutation_owners: mutation_owner::MutationOwnerRegistry,
    agent: Mutex<RuntimeAgent>,
    inbox_schedule: inbox_wake::InboxSchedule,
    // Boxed: the resident handle is carried across retirement awaits, and
    // inlining it would widen every frame that holds the taken session.
    acp_session: Mutex<Option<Box<acp::AcpResidentSession>>>,
    acp_model_live: std::sync::Mutex<Option<acp_model::LiveAcpModel>>,
    acp_model_cache: Arc<acp_model_cache::AcpModelDiscoveryCache>,
    workspace_state_git_cache: Arc<workspace_git_cache::WorkspaceStateGitCache>,
    /// Pending operator-facing ACP permission and elicitation requests.
    acp_interactions: Mutex<std::collections::BTreeMap<String, acp::PendingAcpInteraction>>,
    /// Recently settled interactions, retained briefly so a late operator
    /// answer is reported as settled instead of nonexistent.
    acp_settled_interactions: Mutex<std::collections::BTreeMap<String, acp::AcpSettledInteraction>>,
    #[cfg(test)]
    acp_test_harness: Mutex<Option<acp::AcpTestHarnessFactory>>,
    // Fault/cancellation fixtures block the original post-SQL install seam.
    #[cfg(test)]
    installation_barrier: Mutex<()>,
    #[cfg(any(test, feature = "http-test-support"))]
    run_loop_test_gate: RwLock<()>,
    object_query_cache: Arc<crate::object_query_cache::ObjectQueryCache>,
    notify: Notify,
    operator_interjection_notify: Notify,
    operator_interjection_revision: Arc<AtomicU64>,
    scheduler_audit_frontier: Arc<AtomicU64>,
    context_tool_policy: ArcSwapOption<context_capture::ContextToolPolicy>,
    provider_cooldown_wait: StdMutex<Option<crate::types::ProviderCooldownWait>>,
    storage: AppStorage,
    runtime_db: RuntimeDb,
    clock: Arc<dyn clock::Clock>,
    base_provider: Arc<dyn AgentProvider>,
    provider: RwLock<Arc<dyn AgentProvider>>,
    turn_fallback_model: RwLock<Option<ModelRouteRef>>,
    turn_provider_admission: StdMutex<Option<Arc<provider_admission::ProviderTurnAdmission>>>,
    context_config: RwLock<ContextConfig>,
    recent_turn_reference_warning_deduper: crate::context::RecentTurnReferenceWarningDeduper,
    resources: resource_refresh::RuntimeResources,
    #[cfg(test)]
    context_capture_checkpoint: context_capture::ContextCaptureCheckpoint,
    config_snapshot: ArcSwap<ConfigSnapshot>,
    view_image_observation_cache:
        Mutex<HashMap<ViewImageObservationCacheKey, ViewImageObservation>>,
    view_image_candidate_health: Mutex<bootstrap::ViewImageCandidateHealth>,
    model_discovery_refreshes: Mutex<HashSet<crate::config::ProviderId>>,
    model_discovery_refresh_notify: Notify,
    callback_base_url: String,
    tools: ToolRegistry,
    system: Arc<LocalSystem>,
    default_agent_id: String,
    host_bridge: Option<RuntimeHostBridge>,
    task_handles: Mutex<HashMap<String, ManagedTaskHandle>>,
    #[cfg(test)]
    last_child_deletion_rejections_for_test: StdMutex<HashMap<String, String>>,
    task_stop_effects: task_stop_effects::TaskStopEffectRegistry,
    owned_task_handles: StdMutex<Vec<join_once::JoinOnce<()>>>,
    owned_task_drain: Mutex<Vec<join_once::JoinOnce<()>>>,
    control_cancellations: control_cancellation::ControlCancellationRegistry,
    mutation_tasks: StdMutex<state_mutation::OwnedMutationTasks>,
    task_queries: task_queries::TaskQueryRegistry,
    task_result_probes: StdMutex<task_result_recovery::TaskResultProbes>,
    input_queries: input_query_roles::InputQueryRegistry,
    current_queries: current_queries::CurrentQueryRegistry,
    recovered_tasks: Mutex<Option<bootstrap::BootstrapTaskRecovery>>,
    recovered_timers: Mutex<Option<resident_scheduling::CapturedScheduling>>,
    bootstrap_result: StdMutex<Option<std::result::Result<(), BootstrapFailure>>>,
    bootstrap_notify: Notify,
    #[cfg(test)]
    bootstrap_reconcile_wait_timeout_override: StdMutex<Option<std::time::Duration>>,
    in_startup_bootstrap: AtomicBool,
    startup_rebuilt_commit_groups: StdMutex<std::collections::BTreeSet<String>>,
    startup_quarantine_fenced: AtomicBool,
    #[cfg(any(test, feature = "http-test-support"))]
    post_commit_fault_hooks: StdMutex<state_mutation::committed_publication::PostCommitFaultHooks>,
    autonomous_continuation_hook: Arc<dyn scheduler::SemanticCandidateSelectionHook>,
    autonomous_continuation_decision_hook:
        RwLock<Option<Arc<dyn scheduler::AsyncSemanticCandidateSelectionHook>>>,
    suppress_next_continue_active_tick: Mutex<bool>,
    shutdown_requested: AtomicBool,
    original_loop_exit_observed: AtomicBool,
    original_loop_monitor: std::sync::OnceLock<tokio::task::AbortHandle>,
    execution_admission: execution_admission::ExecutionAdmission,
    transition_faults: StdMutex<std::collections::VecDeque<TransitionFaultPoint>>,
    #[cfg(any(test, feature = "http-test-support"))]
    timer_creation_faults: StdMutex<std::collections::VecDeque<waiting::TimerCreationFault>>,
    #[cfg(any(test, feature = "http-test-support"))]
    post_commit_projection_faults: StdMutex<std::collections::VecDeque<PostCommitProjectionFault>>,
    #[cfg(test)]
    terminal_transition_faults: StdMutex<std::collections::VecDeque<TransitionFaultPoint>>,
    #[cfg(test)]
    terminal_settlement_trace: StdMutex<Option<Vec<TerminalSettlementStep>>>,
    #[cfg(test)]
    claim_transition_faults: StdMutex<std::collections::VecDeque<TransitionFaultPoint>>,
    #[cfg(test)]
    completion_binding_replacement: StdMutex<Option<WorkItemExecutionBinding>>,
    #[cfg(test)]
    task_transition_conflicts_remaining: AtomicUsize,
    #[cfg(test)]
    task_transition_snapshot_pause:
        StdMutex<Option<Arc<task_state_reducer::TaskTransitionSnapshotPause>>>,
    #[cfg(test)]
    terminal_task_transition_conflicts_remaining: AtomicUsize,
    #[cfg(test)]
    fail_after_next_runtime_claim: AtomicBool,
    #[cfg(all(test, holon_lib_test_shard = "d"))]
    operator_dispatch_reader_failure: StdMutex<Option<bool>>,
    #[cfg(test)]
    fail_non_retryable_after_next_runtime_claim: AtomicBool,
    #[cfg(test)]
    claim_work_item_plan_status_before_commit:
        StdMutex<Option<(String, crate::types::WorkItemPlanStatus)>>,
    #[cfg(test)]
    claim_snapshot_before_commit: StdMutex<Option<ClaimSnapshotHook>>,
    #[cfg(test)]
    bootstrap_inactive_queue_before_commit:
        StdMutex<Option<BootstrapInactiveQueueBeforeCommitHook>>,
    #[cfg(test)]
    terminal_tool_interjection_checkpoint: TerminalToolInterjectionCheckpoint,
    #[cfg(test)]
    queued_message_projection_checkpoint: StdMutex<Option<Arc<TransitionTestCheckpoint>>>,
    #[cfg(test)]
    provider_pause_commit_checkpoint: StdMutex<Option<Arc<TransitionTestCheckpoint>>>,
    #[cfg(test)]
    producer_terminal_commit_checkpoint: StdMutex<Option<Arc<TransitionTestCheckpoint>>>,
    #[cfg(test)]
    transition_notifications_checkpoint: StdMutex<Option<Arc<TransitionTestCheckpoint>>>,
    transition_warnings: StdMutex<Vec<PostCommitWarning>>,
}

#[cfg(test)]
pub(crate) type BootstrapInactiveQueueBeforeCommitHook = Arc<
    dyn Fn(&RuntimeDb, &resident_input_evidence::InputEvidenceScope) -> Result<()> + Send + Sync,
>;

#[cfg(test)]
type ClaimSnapshotHook = Box<
    dyn FnOnce(
            RuntimeHandle,
            Option<Arc<provider_admission::ProviderTurnAdmission>>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
        + Send,
>;

#[cfg(test)]
#[derive(Default)]
struct TerminalToolInterjectionCheckpoint {
    armed: AtomicBool,
    reached: Notify,
    release: Notify,
}

#[cfg(test)]
#[derive(Default)]
struct TransitionTestCheckpoint {
    reached: Notify,
    release: Notify,
}

const SCHEDULER_ACCEPTANCE_FIXTURES_ENV: &str = "HOLON_SCHEDULER_ACCEPTANCE_FIXTURES";

fn boolean_env(name: &str) -> Result<Option<bool>> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(None);
    };
    let value = match value.to_string_lossy().trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => return Err(anyhow!("{name} expects a boolean")),
    };
    Ok(Some(value))
}

pub fn require_scheduler_acceptance_fixtures_enabled() -> Result<()> {
    if boolean_env(SCHEDULER_ACCEPTANCE_FIXTURES_ENV)? != Some(true) {
        return Err(anyhow!(
            "scheduler acceptance fixtures require {SCHEDULER_ACCEPTANCE_FIXTURES_ENV}=true"
        ));
    }
    Ok(())
}

#[cfg(test)]
fn scheduler_acceptance_fixtures_enabled_from_values(
    acceptance_fixtures: Option<&str>,
) -> Result<bool> {
    fn parse(name: &str, value: Option<&str>) -> Result<Option<bool>> {
        let Some(value) = value else {
            return Ok(None);
        };
        match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(Some(true)),
            "0" | "false" | "no" | "off" => Ok(Some(false)),
            _ => Err(anyhow!("{name} expects a boolean")),
        }
    }
    Ok(parse(SCHEDULER_ACCEPTANCE_FIXTURES_ENV, acceptance_fixtures)? == Some(true))
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod scheduler_acceptance_gate_tests;

fn execution_protocol_completion_transition_from_prepared(
    record: &QueueEntryRecord,
    terminal_turn: &TurnRecord,
    prepared: &PreparedWorkItemCompletion,
) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
    use crate::domain::execution_protocol::{
        CompleteWorkItemExecution, ConversationOutcome, ExecutionAttemptState, ExecutionOutcome,
        ExecutionOutcomeRecord, ExecutionProtocolCommand, RegisterWorkItemExecution,
        SettleExecution, WorkItemExecutionState, WorkItemOutcome,
    };

    anyhow::ensure!(
        record.status == QueueEntryStatus::Processed,
        "completion commit requires a processed source queue claim"
    );
    let state = prepared
        .expected_execution_protocol_state
        .as_ref()
        .ok_or_else(|| anyhow!("completion commit requires canonical execution state"))?;
    let intent = prepared
        .record
        .completion_intent
        .as_ref()
        .ok_or_else(|| anyhow!("completion commit intent is missing"))?;
    let activation_id = intent
        .source_activation_id
        .as_deref()
        .ok_or_else(|| anyhow!("completion commit activation identity is missing"))?;
    let attempt = state
        .attempts
        .get(activation_id)
        .ok_or_else(|| anyhow!("completion commit execution attempt is missing"))?;
    anyhow::ensure!(
        attempt.state == ExecutionAttemptState::Open,
        "completion commit requires an open execution attempt"
    );
    let authoritative = state
        .work_items
        .get(&prepared.record.id)
        .or(prepared.legacy_work_item_execution.as_ref())
        .ok_or_else(|| anyhow!("completion commit WorkItem execution state is missing"))?;
    anyhow::ensure!(
        intent.work_item_id == prepared.record.id
            && intent.source_activation_id.as_deref() == Some(attempt.attempt_id.as_str())
            && intent.source_message_id.as_deref() == Some(record.message_id.as_str())
            && intent.source_turn_id.as_deref() == Some(terminal_turn.turn_id.as_str())
            && intent.result_brief_id.as_deref() == Some(prepared.brief.id.as_str())
            && prepared.record.result_brief_id.as_deref() == Some(prepared.brief.id.as_str()),
        "completion commit intent does not match the admitted execution"
    );
    anyhow::ensure!(
        intent.expected_work_revision.checked_add(1) == Some(prepared.record.revision)
            && intent.expected_work_revision == authoritative.source_revision,
        "completion commit WorkItem revision changed before settlement"
    );
    anyhow::ensure!(
        prepared.brief.kind.is_success()
            && prepared.brief.work_item_id.as_deref() == Some(prepared.record.id.as_str())
            && prepared.brief.turn_id.as_deref() == Some(terminal_turn.turn_id.as_str())
            && prepared.brief.related_message_id.as_deref() == Some(record.message_id.as_str())
            && !prepared.brief.text.trim().is_empty(),
        "completion commit brief evidence is invalid"
    );

    anyhow::ensure!(
        attempt.agent_id == record.agent_id
            && attempt.binding.matches_agent_partition(&record.agent_id),
        "completion commit execution binding does not match the agent"
    );
    let commands = match (attempt.binding.work_item_id(), attempt.binding.is_command()) {
        (Some(work_item_id), false) => {
            anyhow::ensure!(
                work_item_id == prepared.record.id,
                "completion commit WorkItem binding mismatch"
            );
            anyhow::ensure!(
                crate::domain::execution_protocol::eligible_work_item_at_generation(
                    &authoritative,
                    attempt.admitted_fences.work_item_generation,
                ),
                "completion commit execution attempt fence is stale"
            );
            vec![ExecutionProtocolCommand::Settle(SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: format!("outcome:complete:{}", attempt.attempt_id),
                    attempt_id: attempt.attempt_id.clone(),
                    outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                        completion: prepared.brief.id.clone(),
                    }),
                    created_at: record.updated_at.to_rfc3339(),
                },
            })]
        }
        (None, false) => {
            anyhow::ensure!(
                !matches!(authoritative.state, WorkItemExecutionState::Terminal { .. }),
                "completion commit detached WorkItem fence is stale"
            );
            let mut commands = Vec::with_capacity(3);
            if !state.work_items.contains_key(&prepared.record.id) {
                commands.push(ExecutionProtocolCommand::RegisterWorkItem(Box::new(
                    RegisterWorkItemExecution {
                        work_item_id: prepared.record.id.clone(),
                        record: authoritative.clone(),
                    },
                )));
            }
            commands.extend([
                ExecutionProtocolCommand::Settle(SettleExecution {
                    outcome: ExecutionOutcomeRecord {
                        outcome_id: format!("outcome:complete:{}", attempt.attempt_id),
                        attempt_id: attempt.attempt_id.clone(),
                        outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
                        created_at: record.updated_at.to_rfc3339(),
                    },
                }),
                ExecutionProtocolCommand::CompleteWorkItem(Box::new(CompleteWorkItemExecution {
                    command_id: format!("completion:work_item:{}", attempt.attempt_id),
                    work_item_id: prepared.record.id.clone(),
                    expected: authoritative.clone(),
                    completion: prepared.brief.id.clone(),
                })),
            ]);
            commands
        }
        (_, true) => {
            bail!(
                "completion commit requires a WorkItem, conversation, or agent-lifecycle execution"
            )
        }
    };

    Ok(
        crate::runtime_db::transitions::ExecutionProtocolTransition {
            bootstrap: None,
            commands,
        },
    )
}

fn execution_protocol_detached_completion_transition_from_prepared(
    prepared: &PreparedWorkItemCompletion,
) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
    use crate::domain::execution_protocol::{
        CompleteWorkItemExecution, ExecutionProtocolCommand, RegisterWorkItemExecution,
    };

    let Some(state) = prepared.expected_execution_protocol_state.as_ref() else {
        return Ok(crate::runtime_db::transitions::ExecutionProtocolTransition::default());
    };
    let authoritative = state
        .work_items
        .get(&prepared.record.id)
        .or(prepared.legacy_work_item_execution.as_ref())
        .ok_or_else(|| anyhow!("detached completion WorkItem execution state is missing"))?;
    let mut commands = Vec::new();
    if !state.work_items.contains_key(&prepared.record.id) {
        commands.push(ExecutionProtocolCommand::RegisterWorkItem(Box::new(
            RegisterWorkItemExecution {
                work_item_id: prepared.record.id.clone(),
                record: authoritative.clone(),
            },
        )));
    }
    commands.push(ExecutionProtocolCommand::CompleteWorkItem(Box::new(
        CompleteWorkItemExecution {
            command_id: format!("completion:detached:{}", prepared.record.id),
            work_item_id: prepared.record.id.clone(),
            expected: authoritative.clone(),
            completion: prepared.brief.id.clone(),
        },
    )));
    for continuation in &prepared.continuations {
        if continuation.state != crate::types::WorkItemContinuationState::Resumed {
            continue;
        }
        let parent = state
            .work_items
            .get(&continuation.suspended_work_item_id)
            .ok_or_else(|| anyhow!("completion parent execution state is missing"))?;
        let (source, outcome) = prepared
            .continuation_resumes
            .get(&continuation.id)
            .context("prepared completion continuation source missing")?
            .clone();
        commands.push(ExecutionProtocolCommand::ResumeWorkItemContinuation(
            Box::new(
                crate::domain::execution_protocol::ResumeWorkItemContinuation {
                    command_id: format!("completion:resume:{}", continuation.id),
                    work_item_id: continuation.suspended_work_item_id.clone(),
                    active_work_item_id: continuation.active_work_item_id.clone(),
                    continuation_id: continuation.id.clone(),
                    expected: parent.clone(),
                    source,
                    outcome,
                },
            ),
        ));
    }
    Ok(
        crate::runtime_db::transitions::ExecutionProtocolTransition {
            bootstrap: None,
            commands,
        },
    )
}

fn canonical_matching_terminal_turn(
    runtime_db: &RuntimeDb,
    record: &QueueEntryRecord,
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    terminal_turn: Option<&TurnRecord>,
) -> Result<Option<TurnRecord>> {
    use crate::runtime_db::input_evidence_snapshot::PlainQueueSettlementTurn;
    let owner = attempt.turn_owner();
    let plain = runtime_db.plain_queue_settlement_turn(attempt, message)?;
    let matches_activation = |turn: &TurnRecord| -> Result<bool> {
        if turn.agent_id != record.agent_id
            || turn.terminal.is_none()
            || turn
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                != Some(record.message_id.as_str())
            || turn.effective_owner() != owner
        {
            return Ok(false);
        }
        if let PlainQueueSettlementTurn::Started(turn_id) = &plain {
            return Ok(turn.turn_id == *turn_id
                && turn.input_message_ids.contains(&message.id)
                && attempt
                    .run_id
                    .as_ref()
                    .is_none_or(|run| turn.run_id.as_ref() == Some(run)));
        }
        let Some(ingress_turn_id) = message.turn_id.as_deref() else {
            return Ok(true);
        };
        if turn.turn_id == ingress_turn_id {
            return Ok(true);
        }
        // Repeated replay keeps the ingress stamp, not the last attempt's Turn.
        let mut replay = turn.replay.clone();
        let mut seen = std::collections::BTreeSet::from([turn.turn_id.clone()]);
        for _ in 0..64 {
            let Some(source) = replay else {
                return Ok(false);
            };
            if source.source_message_id != record.message_id
                || !seen.insert(source.source_turn_id.clone())
            {
                return Ok(false);
            }
            if source.source_turn_id == ingress_turn_id {
                return Ok(true);
            }
            let Some(prior) = runtime_db
                .turn_records()
                .by_id(Some(&record.agent_id), &source.source_turn_id)?
            else {
                return Ok(false);
            };
            if prior.agent_id != record.agent_id
                || prior
                    .trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.as_deref())
                    != Some(record.message_id.as_str())
                || prior.effective_owner() != owner
            {
                return Ok(false);
            }
            replay = prior.replay;
        }
        Ok(false)
    };
    if matches!(plain, PlainQueueSettlementTurn::NoStart) {
        return Ok(None);
    }
    if let Some(turn) = terminal_turn {
        if matches_activation(turn)? {
            return Ok(Some(turn.clone()));
        }
    }
    if let PlainQueueSettlementTurn::Started(turn_id) = &plain {
        return match runtime_db
            .turn_records()
            .by_id(Some(&record.agent_id), turn_id)?
        {
            Some(turn) if matches_activation(&turn)? => Ok(Some(turn)),
            _ => Ok(None),
        };
    }
    for turn in runtime_db
        .turn_records()
        .recent_for_agent(&record.agent_id, usize::MAX)?
    {
        if matches_activation(&turn)? {
            return Ok(Some(turn));
        }
    }
    Ok(None)
}

fn provider_failure_exact_wait(
    storage: &AppStorage,
    state: &crate::domain::execution_protocol::ExecutionProtocolState,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    message: &MessageEnvelope,
    terminal_turn: &TurnRecord,
    work_item_id: &str,
) -> Result<Option<crate::domain::execution_protocol::WaitReference>> {
    use crate::domain::execution_protocol::{ExecutionSourceIdentity, WaitReference};

    if !matches!(
        terminal_turn
            .terminal
            .as_ref()
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::DeferredToFallback | TurnTerminalKind::ProviderFailedNeedsRecovery)
    ) {
        return Ok(None);
    }
    let (wait_id, root_message) = match &attempt.source.identity {
        ExecutionSourceIdentity::TriggeredWait {
            wait_id,
            trigger_message_id,
            ..
        } if trigger_message_id == &message.id => (wait_id.clone(), message.clone()),
        ExecutionSourceIdentity::RuntimeRecovery { .. } => {
            let source = provider_recovery::resolve(storage, message, state)?;
            if !source.matches_attempt(message, terminal_turn, attempt, state, |id| {
                storage.read_turn_by_id(id)
            })? {
                return Ok(None);
            }
            let Some(wait_id) = source.exact_wait_id() else {
                return Ok(None);
            };
            (wait_id.to_owned(), source.root_message)
        }
        _ => return Ok(None),
    };
    Ok(
        provider_recovery::resolved_exact_wait(storage, &root_message, work_item_id, &wait_id)?
            .map(|_| WaitReference { wait_id }),
    )
}

// Exercise the real historical writer, including incarnation-qualified facts.
#[cfg(test)]
tokio::task_local! {
    static LEGACY_WAIT_INTERRUPT: &'static str;
}

fn execution_protocol_settlement_transition_from_facts(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    record: &QueueEntryRecord,
    terminal_turn: Option<&TurnRecord>,
) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
    use crate::domain::execution_protocol::{
        CommandResult, ConversationOutcome, ExecutionAttemptState, ExecutionOutcome,
        ExecutionOutcomeRecord, ExecutionProtocolCommand, InterruptExecution, SettleExecution,
        WaitReference, WorkItemOutcome,
    };
    use crate::types::TurnOwner;

    let Some(state) = runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized(&record.agent_id)?
    else {
        return Ok(Default::default());
    };
    let Some(attempt) = execution_attempt_for_message(&state, &record.message_id) else {
        return Ok(Default::default());
    };
    if attempt.state != ExecutionAttemptState::Open {
        return Ok(Default::default());
    }
    if runtime_db.operator_aborted_input(&record.agent_id, &record.message_id)? {
        return Ok(
            crate::runtime_db::transitions::ExecutionProtocolTransition {
                bootstrap: None,
                commands: vec![crate::runtime_db::current_run_abort::settle_attempt(
                    attempt,
                    record.updated_at,
                )],
            },
        );
    }
    let interrupted = |reason: &str| crate::runtime_db::transitions::ExecutionProtocolTransition {
        bootstrap: None,
        commands: vec![ExecutionProtocolCommand::Interrupt(InterruptExecution {
            attempt_id: attempt.attempt_id.clone(),
            outcome_id: format!("outcome:interrupted:{}", attempt.attempt_id),
            reason: reason.to_string(),
            interrupted_at: record.updated_at.to_rfc3339(),
        })],
    };
    if record.status == QueueEntryStatus::Aborted {
        if let Some(transition) = provider_admission::local_dispatch_failure_settlement(
            storage,
            runtime_db,
            record,
            terminal_turn,
            attempt,
        )? {
            return Ok(transition);
        }
        if let Some(transition) = context_recovery::context_budget_failure_settlement(
            storage,
            runtime_db,
            record,
            terminal_turn,
            attempt,
        )? {
            return Ok(transition);
        }
        // A terminal failure consumed the input. Interrupt would retain a replay
        // anchor even though the queue and Turn both forbid that replay.
        #[cfg(test)]
        if let Ok(reason) = LEGACY_WAIT_INTERRUPT.try_with(|reason| *reason) {
            return Ok(interrupted(reason));
        }
        use crate::domain::execution_protocol::ExecutionSourceIdentity;
        if let (
            ExecutionSourceIdentity::TriggeredWait {
                wait_id,
                trigger_message_id,
                ..
            },
            Some(owner),
        ) = (&attempt.source.identity, attempt.binding.work_item_id())
        {
            if let Some(message) = storage.read_message_by_id(&record.message_id)? {
                if trigger_message_id == &message.id
                    && message.message_seq == Some(attempt.source.generation)
                    && provider_recovery::resolved_exact_wait(storage, &message, owner, wait_id)?
                        .is_some_and(|wait| {
                            wait.kind == crate::types::WaitConditionKind::External
                                && wait.cancelled_at.is_none()
                        })
                    && canonical_matching_terminal_turn(
                        runtime_db,
                        record,
                        &message,
                        attempt,
                        terminal_turn,
                    )?
                    .and_then(|turn| turn.terminal)
                    .is_some_and(|terminal| {
                        terminal.kind == TurnTerminalKind::Aborted
                            && terminal.reason.as_deref() == Some("runtime_error")
                    })
                {
                    return Ok(
                        crate::runtime_db::transitions::ExecutionProtocolTransition {
                            bootstrap: None,
                            commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                                outcome: ExecutionOutcomeRecord {
                                    outcome_id: format!(
                                        "outcome:runtime_error:{}",
                                        attempt.attempt_id
                                    ),
                                    attempt_id: attempt.attempt_id.clone(),
                                    outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Aborted {
                                        reason: "runtime_error".into(),
                                    }),
                                    created_at: record.updated_at.to_rfc3339(),
                                },
                            })],
                        },
                    );
                }
            }
        }
    }
    if record.status != QueueEntryStatus::Processed {
        return Ok(interrupted("runtime_interrupted"));
    }
    let Some(message) = storage.read_message_by_id(&record.message_id)? else {
        return Ok(interrupted("source_message_missing"));
    };
    let owner = attempt.turn_owner();
    let matching_terminal_turn =
        canonical_matching_terminal_turn(runtime_db, record, &message, attempt, terminal_turn)?;
    let Some(terminal_turn) = matching_terminal_turn else {
        return Err(
            crate::domain::execution_protocol::ExecutionSettlementConflict::MissingTerminalTurn {
                attempt_id: attempt.attempt_id.clone(),
                message_id: record.message_id.clone(),
                owner_work_item_id: owner.work_item_id().map(ToString::to_string),
            }
            .into(),
        );
    };

    let outcome = match &owner {
        TurnOwner::WorkItem { work_item_id } => {
            let Some(authoritative_work) = state.work_items.get(work_item_id) else {
                return Ok(interrupted("work_item_execution_missing"));
            };
            if !crate::domain::execution_protocol::eligible_work_item_at_generation(
                authoritative_work,
                attempt.admitted_fences.work_item_generation,
            ) {
                return Ok(interrupted("work_item_execution_attempt_mismatch"));
            }
            let matching_continuations = runtime_db
                .work_item_continuations()
                .active_for_agent(&record.agent_id)?
                .into_iter()
                .filter(|frame| {
                    frame.suspended_work_item_id == *work_item_id
                        && frame.turn_id.as_deref() == Some(terminal_turn.turn_id.as_str())
                })
                .collect::<Vec<_>>();
            match matching_continuations.as_slice() {
                [frame] => {
                    let Some(target) = storage.latest_work_item(&frame.active_work_item_id)? else {
                        return Ok(interrupted("yield_target_missing"));
                    };
                    let Some(target_execution) = state.work_items.get(&target.id) else {
                        return Ok(interrupted("yield_target_execution_missing"));
                    };
                    if target.agent_id != record.agent_id
                        || target.state != crate::types::WorkItemState::Open
                        || target_execution.source_revision != target.revision
                        || !matches!(
                            target_execution.state,
                            crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
                        )
                    {
                        return Ok(interrupted("yield_target_not_runnable"));
                    }
                    ExecutionOutcome::WorkItem(WorkItemOutcome::Yield {
                        target_work_item_id: target.id,
                    })
                }
                [] => {
                    let Some(work_item) = runtime_db.work_items().latest(work_item_id)? else {
                        return Ok(interrupted("work_item_missing"));
                    };
                    let completion_intent = work_item.completion_intent.as_ref();
                    if let Some(intent) = completion_intent {
                        if intent.work_item_id != *work_item_id
                            || intent.source_activation_id.as_deref()
                                != Some(attempt.attempt_id.as_str())
                            || intent.source_message_id.as_deref()
                                != Some(record.message_id.as_str())
                            || intent.source_turn_id.as_deref()
                                != Some(terminal_turn.turn_id.as_str())
                            // A direct completion writes one revision; the legacy
                            // intent/bind path writes Completing then Completed.
                            || !matches!(
                                work_item.revision.checked_sub(intent.expected_work_revision),
                                Some(1 | 2)
                            )
                        {
                            return Ok(interrupted("completion_intent_mismatch"));
                        }
                        let Some(brief_id) = intent.result_brief_id.as_deref().filter(|brief_id| {
                            work_item.result_brief_id.as_deref() == Some(*brief_id)
                        }) else {
                            return Ok(interrupted("completion_brief_binding_missing"));
                        };
                        let Some(brief) = storage.read_brief_by_id(brief_id)?.filter(|brief| {
                            brief.kind.is_success()
                                && brief.work_item_id.as_deref() == Some(work_item_id.as_str())
                                && brief.turn_id.as_deref() == Some(terminal_turn.turn_id.as_str())
                                && brief.related_message_id.as_deref()
                                    == Some(record.message_id.as_str())
                                && !brief.text.trim().is_empty()
                        }) else {
                            return Ok(interrupted("completion_brief_evidence_missing"));
                        };
                        ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                            completion: brief.id,
                        })
                    } else {
                        if work_item.state != crate::types::WorkItemState::Open
                            || work_item.result_brief_id.is_some()
                        {
                            return Ok(interrupted("completion_intent_missing"));
                        }
                        let recovery_wait_id = if matches!(
                            attempt.source.identity,
                            crate::domain::execution_protocol::ExecutionSourceIdentity::RuntimeRecovery {
                                ..
                            }
                        ) {
                            let unresolved_waits = storage
                                .raw_unresolved_wait_conditions_for_agent(&record.agent_id)?
                                .into_iter()
                                .filter(|wait| {
                                    wait.work_item_id.as_deref() == Some(work_item_id.as_str())
                                })
                                .collect::<Vec<_>>();
                            match unresolved_waits.as_slice() {
                                [] => None,
                                [wait] => Some(wait.id.clone()),
                                _ => return Ok(interrupted("wait_outcome_ambiguous")),
                            }
                        } else {
                            None
                        };
                        if let Some(wait_id) = recovery_wait_id {
                            ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                                wait: WaitReference { wait_id },
                            })
                        } else {
                            // Settlement inspects raw durable wait facts so read-model readiness
                            // cannot become reverse authority over the canonical outcome.
                            let unresolved_waits = storage
                                .raw_unresolved_wait_conditions_for_agent(&record.agent_id)?
                                .into_iter()
                                .filter(|wait| {
                                    wait.work_item_id.as_deref() == Some(work_item_id.as_str())
                                })
                                .collect::<Vec<_>>();
                            let current_turn_waits = unresolved_waits
                                .iter()
                                .filter(|wait| {
                                    wait.status == crate::types::WaitConditionStatus::Active
                                        && wait.turn_id.as_deref()
                                            == Some(terminal_turn.turn_id.as_str())
                                })
                                .collect::<Vec<_>>();
                            match (unresolved_waits.as_slice(), current_turn_waits.as_slice()) {
                                ([], []) => {
                                    if authoritative_work.source_revision != work_item.revision {
                                        return Ok(interrupted(
                                            "work_item_execution_revision_mismatch",
                                        ));
                                    }
                                    let failed_exact_wait = provider_failure_exact_wait(
                                        storage,
                                        &state,
                                        attempt,
                                        &message,
                                        &terminal_turn,
                                        work_item_id,
                                    )?;
                                    ExecutionOutcome::WorkItem(match failed_exact_wait {
                                        // The provider hop has not fulfilled this exact source.
                                        Some(wait) => WorkItemOutcome::Wait { wait },
                                        None => WorkItemOutcome::Continue,
                                    })
                                }
                                ([_], [wait]) => {
                                    ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                                        wait: WaitReference {
                                            wait_id: wait.id.clone(),
                                        },
                                    })
                                }
                                ([_], []) => {
                                    return Ok(interrupted("wait_outcome_turn_mismatch"));
                                }
                                _ => return Ok(interrupted("wait_outcome_ambiguous")),
                            }
                        }
                    }
                }
                _ => return Ok(interrupted("yield_continuation_ambiguous")),
            }
        }
        TurnOwner::Conversation { .. } | TurnOwner::AgentLifecycle { .. } => {
            let active_waits = storage
                .latest_wait_conditions_for_agent(&record.agent_id)?
                .into_iter()
                .filter(|wait| {
                    wait.work_item_id.is_none()
                        && wait.turn_id.as_deref() == Some(terminal_turn.turn_id.as_str())
                        && wait.status == crate::types::WaitConditionStatus::Active
                })
                .collect::<Vec<_>>();
            match active_waits.as_slice() {
                [] => ExecutionOutcome::Conversation(ConversationOutcome::Replied),
                [wait] => ExecutionOutcome::Conversation(ConversationOutcome::Wait {
                    wait: WaitReference {
                        wait_id: wait.id.clone(),
                    },
                }),
                _ => return Ok(interrupted("ambiguous_lifecycle_waits")),
            }
        }
        TurnOwner::Command => ExecutionOutcome::Command(CommandResult::Applied {
            references: vec![
                format!("message:{}", record.message_id),
                format!("turn:{}", terminal_turn.turn_id),
            ],
        }),
    };
    Ok(
        crate::runtime_db::transitions::ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: format!("outcome:message:{}", record.message_id),
                    attempt_id: attempt.attempt_id.clone(),
                    outcome,
                    created_at: record.updated_at.to_rfc3339(),
                },
            })],
        },
    )
}

fn execution_settlement_conflict(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<crate::domain::execution_protocol::ExecutionSettlementConflict>()
            .is_some()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalSettlementReadback {
    Committed,
    NotCommitted,
    Ambiguous,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalSettlementStep {
    Write(TurnTerminalKind),
    Readback(TerminalSettlementReadback),
    Backoff(std::time::Duration),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalSettlementDisposition {
    Intended,
    AbortedFallback,
}

#[derive(Debug, Clone)]
struct TerminalAgentStateUpdate {
    last_runtime_failure: Option<RuntimeFailureSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TerminalExecutionSettlementWitness {
    attempt_id: String,
    expected_outcome: Option<crate::domain::execution_protocol::ExecutionOutcomeRecord>,
    expected_attempt_state: Option<crate::domain::execution_protocol::ExecutionAttemptState>,
}

impl TerminalExecutionSettlementWitness {
    fn unmaterialized(attempt_id: String) -> Self {
        Self {
            attempt_id,
            expected_outcome: None,
            expected_attempt_state: None,
        }
    }
}

fn terminal_execution_open_attempt_id(
    runtime_db: &RuntimeDb,
    record: &QueueEntryRecord,
) -> Result<Option<String>> {
    Ok(runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized(&record.agent_id)?
        .as_ref()
        .and_then(|state| execution_attempt_for_message(state, &record.message_id))
        .filter(|attempt| {
            attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Open
        })
        .map(|attempt| attempt.attempt_id.clone()))
}

fn terminal_execution_settlement_witness(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    record: &QueueEntryRecord,
    transition: &turn::TurnTerminalTransition,
) -> Result<Option<TerminalExecutionSettlementWitness>> {
    let execution_protocol =
        if let Some(prepared) = transition.prepared_work_item_completion.as_ref() {
            execution_protocol_completion_transition_from_prepared(
                record,
                &transition.turn_record,
                prepared,
            )?
        } else if let Some(prepared) = transition.prepared_wait_for.as_ref() {
            prepared.execution_protocol.clone()
        } else {
            execution_protocol_settlement_transition_from_facts(
                storage,
                runtime_db,
                record,
                Some(&transition.turn_record),
            )?
        };
    let settlements = execution_protocol
        .commands
        .iter()
        .filter_map(|command| match command {
            crate::domain::execution_protocol::ExecutionProtocolCommand::Settle(command) => {
                Some(Ok(TerminalExecutionSettlementWitness {
                    attempt_id: command.outcome.attempt_id.clone(),
                    expected_outcome: Some(command.outcome.clone()),
                    expected_attempt_state: Some(
                        crate::domain::execution_protocol::ExecutionAttemptState::Settled,
                    ),
                }))
            }
            crate::domain::execution_protocol::ExecutionProtocolCommand::Interrupt(command) => {
                Some((|| {
                    let state = runtime_db
                        .transitions()
                        .load_execution_protocol_state_if_initialized(&record.agent_id)?
                        .ok_or_else(|| {
                            anyhow!("terminal interruption requires canonical execution state")
                        })?;
                    let interrupted =
                        crate::domain::execution_protocol::interrupt_execution(&state, command)
                            .map_err(|error| anyhow!(error))?;
                    let outcome = interrupted
                        .state
                        .outcomes
                        .get(&command.outcome_id)
                        .cloned()
                        .ok_or_else(|| {
                            anyhow!(
                                "terminal interruption did not materialize its execution outcome"
                            )
                        })?;
                    Ok(TerminalExecutionSettlementWitness {
                        attempt_id: command.attempt_id.clone(),
                        expected_outcome: Some(outcome),
                        expected_attempt_state: Some(
                            crate::domain::execution_protocol::ExecutionAttemptState::Interrupted,
                        ),
                    })
                })())
            }
            _ => None,
        })
        .collect::<Result<Vec<_>>>()?;
    anyhow::ensure!(
        settlements.len() <= 1,
        "terminal settlement prepared multiple execution outcomes"
    );
    Ok(settlements.into_iter().next())
}

fn execution_attempt_for_message<'a>(
    state: &'a crate::domain::execution_protocol::ExecutionProtocolState,
    message_id: &str,
) -> Option<&'a crate::domain::execution_protocol::ExecutionAttempt> {
    state
        .attempts
        .values()
        .filter(|attempt| attempt.source_message_id.as_deref() == Some(message_id))
        .max_by(|left, right| {
            left.admitted_at
                .cmp(&right.admitted_at)
                .then_with(|| left.attempt_id.cmp(&right.attempt_id))
        })
}

fn execution_attempt_has_task_result_source(
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
) -> bool {
    matches!(
        &attempt.source.identity,
        crate::domain::execution_protocol::ExecutionSourceIdentity::TaskResult { .. }
    )
}

pub(crate) enum TaskResultClaimRecovery {
    Replayable {
        transition: crate::runtime_db::transitions::ExecutionProtocolTransition,
        reason: &'static str,
    },
    Revoked {
        wait: WaitConditionRecord,
        reason: &'static str,
    },
    MissingWait,
    RequiresInactiveRuntime,
    Ineligible {
        reason: &'static str,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum TaskResultClaimRecoveryAuthority {
    Diagnostic,
    RuntimeTerminatedBootstrap,
}

pub(crate) fn task_result_reentry_is_allowed(
    work_item: &WorkItemRecord,
    work_item_id: &str,
    wait: &WaitConditionRecord,
) -> bool {
    work_item.state == WorkItemState::Open
        && work_item.id == work_item_id
        && wait.work_item_id.as_deref() == Some(work_item_id)
        && wait.kind == crate::types::WaitConditionKind::Task
        && wait.status == WaitConditionStatus::Resolved
}

fn exact_task_result_claim_recovery(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    work_item_id: &str,
    interrupted_at: chrono::DateTime<Utc>,
    authority: TaskResultClaimRecoveryAuthority,
) -> Result<TaskResultClaimRecovery> {
    let task = message
        .task_id
        .as_deref()
        .map(|id| storage.latest_task_record(id))
        .transpose()?
        .flatten();
    let waits = storage.latest_wait_conditions_for_agent(&message.agent_id)?;
    let work_item = runtime_db.work_items().latest(work_item_id)?;
    exact_task_result_claim_recovery_from_facts(
        message,
        attempt,
        work_item_id,
        interrupted_at,
        authority,
        task.as_ref(),
        &waits,
        work_item.as_ref(),
    )
}

pub(crate) fn exact_task_result_claim_recovery_from_facts(
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    work_item_id: &str,
    interrupted_at: chrono::DateTime<Utc>,
    authority: TaskResultClaimRecoveryAuthority,
    task: Option<&TaskRecord>,
    waits: &[WaitConditionRecord],
    work_item: Option<&WorkItemRecord>,
) -> Result<TaskResultClaimRecovery> {
    use crate::domain::execution_protocol::{
        ExecutionSourceIdentity, RecoverInterruptedTaskResultClaim,
        RecoverUnadvancedTaskResultClaim,
    };

    let ExecutionSourceIdentity::TaskResult {
        task_id,
        result_message_id,
    } = &attempt.source.identity
    else {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "execution_source_not_task_result",
        });
    };
    if result_message_id != &message.id
        || message.kind != MessageKind::TaskResult
        || message.authority_class != AuthorityClass::RuntimeInstruction
        || message.admission_context != Some(AdmissionContext::RuntimeOwned)
        || message.delivery_surface != Some(MessageDeliverySurface::TaskRejoin)
        || message.task_id.as_deref() != Some(task_id.as_str())
        || message.work_item_id.as_deref() != Some(work_item_id)
        || !matches!(&message.origin, MessageOrigin::Task { task_id: origin } if origin == task_id)
    {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "task_result_message_identity_mismatch",
        });
    }
    let Some(task) = task else {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "task_result_task_missing",
        });
    };
    let Ok(rejoin) = task.rejoin_fence() else {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "task_result_rejoin_fence_missing",
        });
    };
    if task.agent_id != message.agent_id
        || task.work_item_id.as_deref() != Some(work_item_id)
        || task.parent_message_id.as_deref() != Some(message.id.as_str())
        || !matches!(
            task.status,
            crate::types::TaskStatus::Completed
                | crate::types::TaskStatus::Failed
                | crate::types::TaskStatus::Cancelled
                | crate::types::TaskStatus::Interrupted
        )
        || attempt.admitted_fences.rejoin.as_ref() != Some(&rejoin)
    {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "task_result_rejoin_identity_mismatch",
        });
    }
    let matching_waits = waits
        .into_iter()
        .filter(|wait| {
            wait.work_item_id.as_deref() == Some(work_item_id)
                && matches!(
                    wait.status,
                    WaitConditionStatus::Resolved | WaitConditionStatus::Cancelled
                )
                && wait.kind == crate::types::WaitConditionKind::Task
                && wait.trigger_message_id() == Some(message.id.as_str())
                && wait.wake_sources.iter().any(|source| {
                    matches!(
                        source,
                        crate::types::WakeSource::TaskResult { task_id: expected }
                            if expected == task_id
                    )
                })
        })
        .collect::<Vec<_>>();
    let wait = match matching_waits.as_slice() {
        [] => None,
        [wait] => Some((*wait).clone()),
        _ => {
            return Ok(TaskResultClaimRecovery::Ineligible {
                reason: "task_result_wait_ambiguous",
            });
        }
    };
    if let Some(wait) = wait.as_ref() {
        if wait.status == WaitConditionStatus::Cancelled {
            return Ok(TaskResultClaimRecovery::Revoked {
                wait: wait.clone(),
                reason: "task_result_wait_cancelled",
            });
        }
    }
    let Some(work_item) = work_item else {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "task_result_work_item_missing",
        });
    };
    let Some(expected_source_revision) = attempt.admitted_fences.work_item_source_revision else {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "task_result_work_item_revision_fence_missing",
        });
    };
    let Some(wait) = wait else {
        return Ok(TaskResultClaimRecovery::MissingWait);
    };
    if !task_result_reentry_is_allowed(work_item, work_item_id, &wait) {
        return Ok(TaskResultClaimRecovery::Ineligible {
            reason: "task_result_work_item_not_runnable",
        });
    }
    let (command, reason) = match work_item.revision.cmp(&expected_source_revision) {
        std::cmp::Ordering::Greater => (
            crate::domain::execution_protocol::ExecutionProtocolCommand::
                RecoverInterruptedTaskResultClaim(Box::new(
                    RecoverInterruptedTaskResultClaim {
                        command_id: format!(
                            "recover_task_result_claim:{}:{}",
                            attempt.attempt_id, work_item.revision
                        ),
                        attempt_id: attempt.attempt_id.clone(),
                        outcome_id: format!("outcome:interrupted:{}", attempt.attempt_id),
                        work_item_id: work_item_id.to_string(),
                        task_id: task_id.clone(),
                        result_message_id: message.id.clone(),
                        wait_id: wait.id,
                        rejoin,
                        expected_source_revision,
                        source_revision: work_item.revision,
                        interrupted_at: interrupted_at.to_rfc3339(),
                    },
                )),
            "stale_task_result_claim_revision",
        ),
        std::cmp::Ordering::Equal => {
            if matches!(authority, TaskResultClaimRecoveryAuthority::Diagnostic) {
                return Ok(TaskResultClaimRecovery::RequiresInactiveRuntime);
            }
            (
                crate::domain::execution_protocol::ExecutionProtocolCommand::
                    RecoverUnadvancedTaskResultClaim(Box::new(
                        RecoverUnadvancedTaskResultClaim {
                            command_id: format!(
                                "recover_unadvanced_task_result_claim:{}:{}",
                                attempt.attempt_id, work_item.revision
                            ),
                            attempt_id: attempt.attempt_id.clone(),
                            outcome_id: format!("outcome:interrupted:{}", attempt.attempt_id),
                            work_item_id: work_item_id.to_string(),
                            task_id: task_id.clone(),
                            result_message_id: message.id.clone(),
                            wait_id: wait.id,
                            rejoin,
                            expected_source_revision,
                            interrupted_at: interrupted_at.to_rfc3339(),
                        },
                    )),
                "unadvanced_task_result_claim",
            )
        }
        std::cmp::Ordering::Less => {
            return Ok(TaskResultClaimRecovery::Ineligible {
                reason: "task_result_work_item_revision_regressed",
            });
        }
    };
    Ok(TaskResultClaimRecovery::Replayable {
        transition: crate::runtime_db::transitions::ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![command],
        },
        reason,
    })
}

fn scheduler_task_result_claim_recovery_candidates(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    agent_id: &str,
    execution_state: Option<&crate::domain::execution_protocol::ExecutionProtocolState>,
) -> Result<Vec<SchedulerTaskResultClaimRecoveryCandidate>> {
    let queue_entries = runtime_db
        .queue_entries()
        .recent(Some(agent_id), usize::MAX)?;
    execution_state
        .into_iter()
        .flat_map(|state| state.attempts.values())
        .filter(|attempt| {
            attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Open
        })
        .filter(|attempt| execution_attempt_has_task_result_source(attempt))
        .filter_map(|attempt| {
            let work_item_id = attempt.binding.work_item_id()?;
            let message_id = attempt.source_message_id.as_deref()?;
            let entry = queue_entries.iter().find(|entry| {
                entry.message_id == message_id && entry.status == QueueEntryStatus::Dequeued
            })?;
            Some((attempt, work_item_id, entry))
        })
        .map(|(attempt, work_item_id, entry)| {
            let mut candidate = SchedulerTaskResultClaimRecoveryCandidate {
                message_id: entry.message_id.clone(),
                activation_id: attempt.attempt_id.clone(),
                work_item_id: work_item_id.to_owned(),
                queue_status: entry.status.clone(),
                health: SchedulerUnsettledClaimHealth::Unhealthy,
                lane_blocked: true,
                // Queue entries currently expose the latest durable update, not a
                // distinct claimed-at timestamp, so this is a diagnostic approximation.
                claim_age_seconds: Utc::now()
                    .signed_duration_since(entry.updated_at)
                    .num_seconds()
                    .max(0) as u64,
                expected_queue_entry: None,
                eligible: false,
                reason: "task_result_claim_evidence_incomplete".into(),
                recovery_decision: "no_op".into(),
                recovery_generation: u32::from(attempt.recovery_of_attempt_id.is_some()),
                evidence: vec![
                    format!("work_item:{work_item_id}"),
                    format!("open_execution_attempt:{}", attempt.attempt_id),
                    format!(
                        "admitted_work_item_revision:{}",
                        attempt
                            .admitted_fences
                            .work_item_source_revision
                            .unwrap_or_default()
                    ),
                ],
                proposed_queue_entry: None,
                proposed_command: None,
            };
            let Some(message) = storage.read_message_by_id(&entry.message_id)? else {
                candidate.reason = "message_missing".into();
                return Ok(candidate);
            };
            let recovery = exact_task_result_claim_recovery(
                storage,
                runtime_db,
                &message,
                attempt,
                work_item_id,
                Utc::now(),
                TaskResultClaimRecoveryAuthority::Diagnostic,
            )?;
            let replay_fence = match &recovery {
                TaskResultClaimRecovery::Replayable { .. }
                | TaskResultClaimRecovery::RequiresInactiveRuntime => {
                    unsettled_claim::ReplayFence::ExactReplayable
                }
                TaskResultClaimRecovery::Revoked { wait, reason } => {
                    candidate.reason = (*reason).into();
                    candidate
                        .evidence
                        .push(format!("cancelled_wait:{}", wait.id));
                    unsettled_claim::ReplayFence::Revoked
                }
                TaskResultClaimRecovery::MissingWait => {
                    candidate.reason = "task_result_wait_missing".into();
                    candidate
                        .evidence
                        .push("task_result_wait:missing".to_string());
                    unsettled_claim::ReplayFence::Missing
                }
                TaskResultClaimRecovery::Ineligible { reason } => {
                    candidate.reason = (*reason).into();
                    unsettled_claim::ReplayFence::Ambiguous
                }
            };
            if replay_fence == unsettled_claim::ReplayFence::Ambiguous
                && attempt.recovery_of_attempt_id.is_none()
            {
                return Ok(candidate);
            }
            let decision =
                unsettled_claim::plan_unsettled_claim(&unsettled_claim::UnsettledClaimFacts {
                    queue_status: entry.status.clone(),
                    attempt_state: attempt.state,
                    terminal_turn_completed: None,
                    replay_fence,
                    recovery_of_attempt_id: attempt.recovery_of_attempt_id.clone(),
                });
            if let unsettled_claim::UnsettledClaimDecision::InterruptAndQuarantine { reason } =
                decision
            {
                let mut proposed_entry = entry.clone();
                proposed_entry.status = QueueEntryStatus::Quarantined;
                proposed_entry.updated_at = Utc::now();
                candidate.eligible = true;
                candidate.health = SchedulerUnsettledClaimHealth::Recoverable;
                candidate.reason = reason.into();
                candidate.recovery_decision = "interrupt_and_quarantine".into();
                candidate.evidence.push("recovery_generation=1".to_string());
                candidate.proposed_queue_entry = Some(proposed_entry);
                candidate.expected_queue_entry = Some(entry.clone());
                candidate.proposed_command = Some(
                    crate::domain::execution_protocol::ExecutionProtocolCommand::Interrupt(
                        crate::domain::execution_protocol::InterruptExecution {
                            attempt_id: attempt.attempt_id.clone(),
                            outcome_id: format!("outcome:interrupted:{}", attempt.attempt_id),
                            reason: reason.into(),
                            interrupted_at: Utc::now().to_rfc3339(),
                        },
                    ),
                );
                return Ok(candidate);
            }
            if let unsettled_claim::UnsettledClaimDecision::QuarantineSettled { reason } = decision
            {
                let mut proposed_entry = entry.clone();
                proposed_entry.status = QueueEntryStatus::Quarantined;
                proposed_entry.updated_at = Utc::now();
                candidate.eligible = true;
                candidate.health = SchedulerUnsettledClaimHealth::Recoverable;
                candidate.reason = reason.into();
                candidate.recovery_decision = "quarantine_settled".into();
                candidate.evidence.push("recovery_generation=1".to_string());
                candidate.proposed_queue_entry = Some(proposed_entry);
                candidate.expected_queue_entry = Some(entry.clone());
                candidate.proposed_command = None;
                return Ok(candidate);
            }
            let (transition, reason) = match recovery {
                TaskResultClaimRecovery::Replayable { transition, reason } => (transition, reason),
                TaskResultClaimRecovery::RequiresInactiveRuntime => {
                    candidate.reason = "requires_inactive_runtime_recovery".into();
                    return Ok(candidate);
                }
                TaskResultClaimRecovery::Revoked { .. }
                | TaskResultClaimRecovery::MissingWait
                | TaskResultClaimRecovery::Ineligible { .. } => return Ok(candidate),
            };
            let [command] = transition.commands.as_slice() else {
                return Ok(candidate);
            };
            let mut proposed_entry = entry.clone();
            proposed_entry.status = QueueEntryStatus::Queued;
            proposed_entry.updated_at = Utc::now();
            candidate.eligible = true;
            candidate.health = SchedulerUnsettledClaimHealth::Recoverable;
            candidate.reason = reason.into();
            candidate.recovery_decision = "interrupt_and_requeue".into();
            candidate.evidence.push(format!(
                "durable_work_item_revision:{}",
                runtime_db
                    .work_items()
                    .latest(work_item_id)?
                    .map(|work| work.revision)
                    .unwrap_or_default()
            ));
            candidate.proposed_queue_entry = Some(proposed_entry);
            candidate.expected_queue_entry = Some(entry.clone());
            candidate.proposed_command = Some(command.clone());
            Ok(candidate)
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulerRecoveryReport {
    pub agent_id: String,
    pub execution_partition_initialized: bool,
    pub candidates: Vec<SchedulerRecoveryCandidate>,
    pub task_result_claim_recoveries: Vec<SchedulerTaskResultClaimRecoveryCandidate>,
    pub continuation_reconciliations: Vec<SchedulerContinuationReconciliationCandidate>,
    pub pending_task_results: Vec<SchedulerPendingTaskResult>,
    pub pending_task_results_truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulerPendingTaskResult {
    pub result_identity: String,
    pub task_id: String,
    pub message_id: String,
    pub owner: crate::types::TurnOwner,
    pub state: String,
    pub deferred_reason: Option<String>,
    pub next_recheck_at: Option<DateTime<Utc>>,
    pub recovery_epoch: u64,
    pub recovery_attempts: u32,
    pub recovery_attempt_limit: u32,
    pub last_recovery_root_attempt_id: Option<String>,
    pub recovery_paused_at: Option<DateTime<Utc>>,
    pub recovery_diagnostic_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulerTaskResultClaimRecoveryCandidate {
    pub message_id: String,
    pub activation_id: String,
    pub work_item_id: String,
    pub queue_status: QueueEntryStatus,
    pub health: SchedulerUnsettledClaimHealth,
    pub lane_blocked: bool,
    pub claim_age_seconds: u64,
    pub expected_queue_entry: Option<QueueEntryRecord>,
    pub eligible: bool,
    pub reason: String,
    pub recovery_decision: String,
    pub recovery_generation: u32,
    pub evidence: Vec<String>,
    pub proposed_queue_entry: Option<QueueEntryRecord>,
    pub proposed_command: Option<crate::domain::execution_protocol::ExecutionProtocolCommand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedulerUnsettledClaimHealth {
    Recoverable,
    Unhealthy,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulerContinuationReconciliationCandidate {
    pub continuation_id: String,
    pub work_item_id: String,
    pub stale_active_work_item_id: Option<String>,
    pub active_work_item_id: String,
    pub eligible: bool,
    pub reason: String,
    pub evidence: Vec<String>,
    pub proposed_command: Option<crate::domain::execution_protocol::ExecutionProtocolCommand>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulerRecoveryCandidate {
    pub kind: SchedulerRecoveryCandidateKind,
    pub message_id: String,
    pub activation_id: String,
    pub work_item_id: Option<String>,
    pub queue_status: QueueEntryStatus,
    pub terminal_turn_id: Option<String>,
    pub eligible: bool,
    pub reason: String,
    pub target_queue_status: Option<QueueEntryStatus>,
    pub evidence: Vec<String>,
    pub expected_queue_entry: Option<QueueEntryRecord>,
    pub proposed_queue_entry: Option<QueueEntryRecord>,
    pub proposed_commands: Vec<crate::domain::execution_protocol::ExecutionProtocolCommand>,
    // Apply requires the in-memory audit candidate; serialized diagnostics
    // are not a replayable repair plan.
    #[serde(skip)]
    offline_dispatch:
        Option<crate::runtime_db::offline_dispatch_repair::OfflineDispatchRepairCandidate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedulerRecoveryCandidateKind {
    UnsettledExecution,
    DequeuedClaim,
}

fn scheduler_continuation_reconciliation_candidates(
    runtime_db: &RuntimeDb,
    agent_id: &str,
    execution_state: Option<&crate::domain::execution_protocol::ExecutionProtocolState>,
    active_continuations: &[crate::types::WorkItemContinuationFrame],
) -> Result<Vec<SchedulerContinuationReconciliationCandidate>> {
    use crate::domain::execution_protocol::{
        ExecutionProtocolCommand, ReconcileWorkItemContinuationYield, WorkItemExecutionState,
    };

    let mut candidates = Vec::new();
    for frame in active_continuations {
        let mut candidate = SchedulerContinuationReconciliationCandidate {
            continuation_id: frame.id.clone(),
            work_item_id: frame.suspended_work_item_id.clone(),
            stale_active_work_item_id: None,
            active_work_item_id: frame.active_work_item_id.clone(),
            eligible: false,
            reason: "execution_partition_missing".into(),
            evidence: vec![format!("continuation:{}", frame.id)],
            proposed_command: None,
        };
        let Some(state) = execution_state else {
            candidates.push(candidate);
            continue;
        };
        if frame.id.is_empty()
            || frame.suspended_work_item_id.is_empty()
            || frame.active_work_item_id.is_empty()
        {
            candidate.reason = "identity_incomplete".into();
            candidates.push(candidate);
            continue;
        }
        let parent_edges = active_continuations
            .iter()
            .filter(|other| other.suspended_work_item_id == frame.suspended_work_item_id)
            .count();
        let child_edges = active_continuations
            .iter()
            .filter(|other| other.active_work_item_id == frame.active_work_item_id)
            .count();
        if parent_edges != 1 || child_edges != 1 {
            candidate.reason = "competing_active_continuation".into();
            candidates.push(candidate);
            continue;
        }
        let mut cursor = frame.active_work_item_id.as_str();
        let mut visited = HashSet::new();
        let mut cycle = false;
        while let Some(next) = active_continuations
            .iter()
            .find(|other| other.suspended_work_item_id == cursor)
        {
            if !visited.insert(next.id.as_str())
                || next.active_work_item_id == frame.suspended_work_item_id
            {
                cycle = true;
                break;
            }
            cursor = next.active_work_item_id.as_str();
        }
        if cycle {
            candidate.reason = "active_continuation_cycle".into();
            candidates.push(candidate);
            continue;
        }
        let Some(parent_execution) = state.work_items.get(&frame.suspended_work_item_id) else {
            candidate.reason = "parent_execution_missing".into();
            candidates.push(candidate);
            continue;
        };
        let WorkItemExecutionState::Paused { generation, reason } = &parent_execution.state else {
            candidate.reason = "parent_not_paused".into();
            candidates.push(candidate);
            continue;
        };
        let Some(stale_target) = reason.strip_prefix("yielded_to:") else {
            candidate.reason = "pause_not_yielded".into();
            candidates.push(candidate);
            continue;
        };
        candidate.stale_active_work_item_id = Some(stale_target.to_string());
        candidate.evidence.extend([
            format!("parent_generation:{generation}"),
            format!(
                "parent_source_revision:{}",
                parent_execution.source_revision
            ),
            format!("canonical_target:{stale_target}"),
            format!("frame_target:{}", frame.active_work_item_id),
        ]);
        if stale_target == frame.active_work_item_id {
            candidate.reason = "already_matched".into();
            candidates.push(candidate);
            continue;
        }
        let Some(parent) = runtime_db
            .work_items()
            .latest(&frame.suspended_work_item_id)?
        else {
            candidate.reason = "parent_missing".into();
            candidates.push(candidate);
            continue;
        };
        let Some(active) = runtime_db.work_items().latest(&frame.active_work_item_id)? else {
            candidate.reason = "active_target_missing".into();
            candidates.push(candidate);
            continue;
        };
        let Some(stale) = runtime_db.work_items().latest(stale_target)? else {
            candidate.reason = "stale_target_missing".into();
            candidates.push(candidate);
            continue;
        };
        if parent.agent_id != agent_id || active.agent_id != agent_id || stale.agent_id != agent_id
        {
            candidate.reason = "cross_agent_identity".into();
            candidates.push(candidate);
            continue;
        }
        if parent.state != WorkItemState::Open
            || parent.revision != parent_execution.source_revision
        {
            candidate.reason = "parent_source_fence_stale".into();
            candidates.push(candidate);
            continue;
        }
        if active.state != WorkItemState::Open {
            candidate.reason = "active_target_not_open".into();
            candidates.push(candidate);
            continue;
        }
        if stale.state != WorkItemState::Completed {
            candidate.reason = "stale_target_not_completed".into();
            candidates.push(candidate);
            continue;
        }
        candidate.eligible = true;
        candidate.reason = "stale_yield_target_reconcilable".into();
        candidate.proposed_command = Some(
            ExecutionProtocolCommand::ReconcileWorkItemContinuationYield(Box::new(
                ReconcileWorkItemContinuationYield {
                    command_id: format!("continuation:reconcile:{}", frame.id),
                    work_item_id: frame.suspended_work_item_id.clone(),
                    continuation_id: frame.id.clone(),
                    stale_active_work_item_id: stale.id.clone(),
                    active_work_item_id: active.id.clone(),
                    expected: parent_execution.clone(),
                    expected_frame_updated_at: frame.updated_at.to_rfc3339(),
                    active_work_item_source_revision: active.revision,
                    stale_active_work_item_source_revision: stale.revision,
                },
            )),
        );
        candidates.push(candidate);
    }
    candidates.sort_by(|left, right| left.continuation_id.cmp(&right.continuation_id));
    Ok(candidates)
}

pub fn scheduler_recovery_report(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    agent_id: &str,
) -> Result<SchedulerRecoveryReport> {
    let execution_state = runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)?;
    let active_continuations = runtime_db
        .work_item_continuations()
        .active_for_agent(agent_id)?;
    let continuation_reconciliations = scheduler_continuation_reconciliation_candidates(
        runtime_db,
        agent_id,
        execution_state.as_ref(),
        &active_continuations,
    )?;
    let task_result_claim_recoveries = scheduler_task_result_claim_recovery_candidates(
        storage,
        runtime_db,
        agent_id,
        execution_state.as_ref(),
    )?;
    let all_queue_entries = runtime_db
        .queue_entries()
        .recent(Some(agent_id), usize::MAX)?;
    let mut candidates = Vec::new();

    if let Some(state) = execution_state.as_ref() {
        for attempt in state.attempts.values() {
            let Some(message_id) = attempt.source_message_id.as_deref() else {
                continue;
            };
            if task_result_claim_recoveries
                .iter()
                .any(|candidate| candidate.activation_id == attempt.attempt_id)
            {
                continue;
            }
            let Some(entry) = all_queue_entries
                .iter()
                .find(|entry| entry.message_id == message_id)
                .cloned()
            else {
                candidates.push(SchedulerRecoveryCandidate {
                    kind: SchedulerRecoveryCandidateKind::UnsettledExecution,
                    message_id: message_id.to_string(),
                    activation_id: attempt.attempt_id.clone(),
                    work_item_id: attempt.binding.work_item_id().map(str::to_owned),
                    queue_status: QueueEntryStatus::Processed,
                    terminal_turn_id: None,
                    eligible: false,
                    reason: "queue_entry_missing".into(),
                    target_queue_status: None,
                    evidence: vec![format!("execution_attempt:{}", attempt.attempt_id)],
                    expected_queue_entry: None,
                    proposed_queue_entry: None,
                    proposed_commands: Vec::new(),
                    offline_dispatch: None,
                });
                continue;
            };
            let work_item_id = attempt.binding.work_item_id().map(str::to_owned);
            if attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Open {
                let mut proposed = entry.clone();
                proposed.status = QueueEntryStatus::Processed;
                proposed.updated_at = Utc::now();
                let (transition, reason, terminal_turn_id) =
                    match execution_protocol_settlement_transition_from_facts(
                        storage, runtime_db, &proposed, None,
                    ) {
                        Ok(transition) if !transition.commands.is_empty() => {
                            let terminal_turn_id = runtime_db
                                .turn_records()
                                .recent_for_agent(agent_id, usize::MAX)?
                                .into_iter()
                                .find(|turn| {
                                    turn.terminal.is_some()
                                        && turn
                                            .trigger
                                            .as_ref()
                                            .and_then(|trigger| trigger.message_id.as_deref())
                                            == Some(message_id)
                                })
                                .map(|turn| turn.turn_id);
                            (transition, "execution_settlement", terminal_turn_id)
                        }
                        Ok(_) => continue,
                        Err(error) if execution_settlement_conflict(&error) => {
                            proposed.status = QueueEntryStatus::Aborted;
                            let transition = execution_protocol_settlement_transition_from_facts(
                                storage, runtime_db, &proposed, None,
                            )?;
                            (transition, "execution_interruption", None)
                        }
                        Err(error) => return Err(error),
                    };
                candidates.push(SchedulerRecoveryCandidate {
                    kind: SchedulerRecoveryCandidateKind::UnsettledExecution,
                    message_id: message_id.to_string(),
                    activation_id: attempt.attempt_id.clone(),
                    work_item_id,
                    queue_status: entry.status.clone(),
                    terminal_turn_id,
                    eligible: true,
                    reason: reason.into(),
                    target_queue_status: Some(proposed.status.clone()),
                    evidence: vec![
                        format!("execution_attempt:{}", attempt.attempt_id),
                        format!("execution_state:{:?}", attempt.state),
                    ],
                    expected_queue_entry: Some(entry),
                    proposed_queue_entry: Some(proposed),
                    proposed_commands: transition.commands,
                    offline_dispatch: None,
                });
            } else if entry.status == QueueEntryStatus::Dequeued {
                let mut proposed = entry.clone();
                proposed.status = if attempt.state
                    == crate::domain::execution_protocol::ExecutionAttemptState::Settled
                {
                    QueueEntryStatus::Processed
                } else {
                    QueueEntryStatus::Aborted
                };
                proposed.updated_at = Utc::now();
                candidates.push(SchedulerRecoveryCandidate {
                    kind: SchedulerRecoveryCandidateKind::DequeuedClaim,
                    message_id: message_id.to_string(),
                    activation_id: attempt.attempt_id.clone(),
                    work_item_id,
                    queue_status: entry.status.clone(),
                    terminal_turn_id: None,
                    eligible: true,
                    reason: "terminal_execution_queue_pending".into(),
                    target_queue_status: Some(proposed.status.clone()),
                    evidence: vec![format!("execution_state:{:?}", attempt.state)],
                    expected_queue_entry: Some(entry),
                    proposed_queue_entry: Some(proposed),
                    proposed_commands: Vec::new(),
                    offline_dispatch: None,
                });
            }
        }
    }

    for entry in all_queue_entries
        .iter()
        .filter(|entry| entry.status == QueueEntryStatus::Dequeued)
    {
        if candidates
            .iter()
            .any(|candidate| candidate.message_id == entry.message_id)
            || task_result_claim_recoveries
                .iter()
                .any(|candidate| candidate.message_id == entry.message_id)
        {
            continue;
        }
        let inspection = (|| {
            let connection = runtime_db.connection()?;
            // This CLI also supports schemas predating dispatch checkpoints.
            let has_checkpoints: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                               WHERE type = 'table' AND name = 'dispatch_memory_checkpoints')",
                [],
                |row| row.get(0),
            )?;
            if !has_checkpoints {
                return Ok(None);
            }
            let mut query = connection.prepare(
                "SELECT turn_id FROM dispatch_memory_checkpoints
                 WHERE agent_id = ?1 AND source_message_id = ?2 AND state = 'started'
                 LIMIT 2",
            )?;
            let turns = query
                .query_map(rusqlite::params![agent_id, entry.message_id], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            match turns.as_slice() {
                [turn_id] => crate::runtime_db::offline_dispatch_repair::inspect_on(
                    &connection,
                    agent_id,
                    turn_id,
                ),
                [] => Ok(None),
                _ => Err(anyhow!("original dispatch checkpoint is ambiguous")),
            }
        })();
        let (offline_dispatch, reason) = match inspection {
            Ok(Some(candidate)) if candidate.message_id == entry.message_id => {
                (Some(candidate), "zero_attempt_orphan_offline_repair".into())
            }
            Ok(Some(_)) => (None, "original_dispatch_source_mismatch".into()),
            Ok(None) => (None, "execution_attempt_missing".into()),
            Err(error) => (None, error.to_string()),
        };
        candidates.push(SchedulerRecoveryCandidate {
            kind: SchedulerRecoveryCandidateKind::DequeuedClaim,
            message_id: entry.message_id.clone(),
            activation_id: scheduler_executor::canonical_activation_id(&entry.message_id),
            work_item_id: None,
            queue_status: entry.status.clone(),
            terminal_turn_id: offline_dispatch
                .as_ref()
                .map(|candidate| candidate.turn_id.clone()),
            eligible: offline_dispatch.is_some(),
            reason,
            target_queue_status: offline_dispatch
                .as_ref()
                .map(|_| QueueEntryStatus::Interrupted),
            evidence: vec!["queue_status=dequeued".into()],
            expected_queue_entry: Some(entry.clone()),
            proposed_queue_entry: None,
            proposed_commands: Vec::new(),
            offline_dispatch,
        });
    }
    candidates.sort_by(|left, right| left.message_id.cmp(&right.message_id));

    let mut pending_task_results = runtime_db
        .task_result_settlements()
        .unsettled_for_agent(agent_id, 129)?;
    let pending_task_results_truncated = pending_task_results.len() > 128;
    pending_task_results.truncate(128);
    let pending_task_results = pending_task_results
        .into_iter()
        .map(|record| SchedulerPendingTaskResult {
            result_identity: record.result_identity,
            task_id: record.task_id,
            message_id: record.message_id,
            owner: record.work_item_id.map_or_else(
                || crate::types::TurnOwner::AgentLifecycle {
                    agent_id: record.agent_id,
                },
                |work_item_id| crate::types::TurnOwner::WorkItem { work_item_id },
            ),
            state: match record.state {
                crate::runtime_db::task_result_settlement::TaskResultSettlementState::PersistedPending => "persisted_pending",
                crate::runtime_db::task_result_settlement::TaskResultSettlementState::CallerAdmitted => "caller_admitted",
                crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled => "settled",
            }
            .into(),
            deferred_reason: record.deferred_reason,
            next_recheck_at: record.next_recheck_at,
            recovery_epoch: record.recovery_epoch,
            recovery_attempts: record.recovery_attempts,
            recovery_attempt_limit: crate::runtime_db::task_result_settlement::TASK_RESULT_RECOVERY_LIMIT,
            last_recovery_root_attempt_id: record.last_recovery_root_attempt_id,
            recovery_paused_at: record.recovery_paused_at,
            recovery_diagnostic_at: record.recovery_diagnostic_at,
        })
        .collect();
    Ok(SchedulerRecoveryReport {
        agent_id: agent_id.to_string(),
        execution_partition_initialized: execution_state.is_some(),
        candidates,
        task_result_claim_recoveries,
        continuation_reconciliations,
        pending_task_results,
        pending_task_results_truncated,
    })
}

pub fn apply_scheduler_recovery_plan(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    agent_id: &str,
    report: &SchedulerRecoveryReport,
) -> Result<(usize, Option<std::path::PathBuf>)> {
    apply_scheduler_recovery_plan_with_options(
        storage,
        runtime_db,
        agent_id,
        report,
        SchedulerRecoveryBackupPolicy::Required,
        None,
        None,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedulerRecoveryBackupPolicy {
    Required,
    SkipApproved,
}

/// Identity-targeted offline repair; caller context is recorded for provenance only.
pub fn rearm_scheduler_task_result_recovery(
    runtime_db: &RuntimeDb,
    agent_id: &str,
    result_identity: &str,
    backup_policy: SchedulerRecoveryBackupPolicy,
) -> Result<(usize, Option<std::path::PathBuf>)> {
    rearm_scheduler_task_result_recovery_with_caller(
        runtime_db,
        agent_id,
        result_identity,
        backup_policy,
        None,
    )
}

pub fn rearm_scheduler_task_result_recovery_with_caller(
    runtime_db: &RuntimeDb,
    agent_id: &str,
    result_identity: &str,
    backup_policy: SchedulerRecoveryBackupPolicy,
    declared_caller: Option<&str>,
) -> Result<(usize, Option<std::path::PathBuf>)> {
    let backup_path = match backup_policy {
        SchedulerRecoveryBackupPolicy::Required => {
            Some(runtime_db.create_verified_backup("task-result-recovery-rearm")?)
        }
        SchedulerRecoveryBackupPolicy::SkipApproved => None,
    };
    let changed = runtime_db
        .task_result_settlements()
        .rearm_recovery_with_caller(agent_id, result_identity, Utc::now(), declared_caller)?;
    Ok((usize::from(changed), backup_path))
}

pub fn apply_scheduler_recovery_plan_with_backup_policy(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    agent_id: &str,
    report: &SchedulerRecoveryReport,
    backup_policy: SchedulerRecoveryBackupPolicy,
) -> Result<(usize, Option<std::path::PathBuf>)> {
    apply_scheduler_recovery_plan_with_options(
        storage,
        runtime_db,
        agent_id,
        report,
        backup_policy,
        None,
        None,
    )
}

pub fn apply_scheduler_recovery_plan_with_maintenance(
    storage: &AppStorage,
    runtime_db: &RuntimeDb,
    agent_id: &str,
    report: &SchedulerRecoveryReport,
    backup_policy: SchedulerRecoveryBackupPolicy,
    maintenance: &crate::runtime_db::OfflineInputMaintenance<'_>,
) -> Result<(usize, Option<std::path::PathBuf>)> {
    apply_scheduler_recovery_plan_with_options(
        storage,
        runtime_db,
        agent_id,
        report,
        backup_policy,
        None,
        Some(maintenance),
    )
}

fn apply_scheduler_recovery_plan_with_options(
    _storage: &AppStorage,
    runtime_db: &RuntimeDb,
    agent_id: &str,
    report: &SchedulerRecoveryReport,
    backup_policy: SchedulerRecoveryBackupPolicy,
    task_result_fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    maintenance: Option<&crate::runtime_db::OfflineInputMaintenance<'_>>,
) -> Result<(usize, Option<std::path::PathBuf>)> {
    let offline_dispatches = report
        .candidates
        .iter()
        .filter_map(|candidate| {
            if candidate.eligible {
                candidate.offline_dispatch.as_ref()
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    if !offline_dispatches.is_empty() {
        anyhow::ensure!(
            maintenance.is_some(),
            "zero-attempt repair requires exclusive offline maintenance"
        );
        anyhow::ensure!(
            offline_dispatches
                .iter()
                .all(|candidate| candidate.agent_id == agent_id),
            "zero-attempt repair belongs to a different agent"
        );
    }
    let recoveries = report
        .candidates
        .iter()
        .filter(|candidate| candidate.eligible && candidate.offline_dispatch.is_none())
        .filter_map(|candidate| {
            Some((
                candidate,
                candidate.expected_queue_entry.as_ref()?,
                candidate.proposed_queue_entry.as_ref()?,
            ))
        })
        .collect::<Vec<_>>();
    let continuation_reconciliation = report
        .continuation_reconciliations
        .iter()
        .filter(|candidate| candidate.eligible)
        .filter_map(|candidate| candidate.proposed_command.clone())
        .collect::<Vec<_>>();
    let task_result_claim_recovery = report
        .task_result_claim_recoveries
        .iter()
        .filter(|candidate| candidate.eligible)
        .filter_map(|candidate| {
            Some((
                candidate,
                candidate.expected_queue_entry.as_ref()?,
                candidate.proposed_queue_entry.as_ref()?,
                candidate.proposed_command.as_ref()?,
            ))
        })
        .collect::<Vec<_>>();
    if offline_dispatches.is_empty()
        && recoveries.is_empty()
        && continuation_reconciliation.is_empty()
        && task_result_claim_recovery.is_empty()
    {
        return Ok((0, None));
    }
    let backup_path = match backup_policy {
        SchedulerRecoveryBackupPolicy::Required => {
            Some(runtime_db.create_verified_backup("scheduler-recovery")?)
        }
        SchedulerRecoveryBackupPolicy::SkipApproved => None,
    };
    let mut applied = false;
    for candidate in offline_dispatches {
        let maintenance =
            maintenance.context("zero-attempt repair requires exclusive offline maintenance")?;
        applied |= runtime_db.transaction(|tx| {
            crate::runtime_db::offline_dispatch_repair::apply_tx(
                tx,
                runtime_db,
                maintenance,
                candidate,
            )
        })?;
    }
    for (candidate, expected_entry, proposed_entry) in recoveries {
        let Some(current_entry) = runtime_db
            .queue_entries()
            .recent(Some(agent_id), usize::MAX)?
            .into_iter()
            .find(|entry| entry.message_id == candidate.message_id)
        else {
            return Err(anyhow!(
                "scheduler recovery queue entry disappeared: {}",
                candidate.message_id
            ));
        };
        if &current_entry != expected_entry && &current_entry != proposed_entry {
            return Err(anyhow!(
                "scheduler recovery queue fence changed: {}",
                candidate.message_id
            ));
        }
        if &current_entry == proposed_entry && candidate.proposed_commands.is_empty() {
            continue;
        }
        let commit = runtime_db
            .transitions()
            .commit_scheduler_recovery_with_maintenance(
                &crate::runtime_db::transitions::QueueTransitionCommand {
                    agent_id: agent_id.to_string(),
                    operation: if proposed_entry.status == QueueEntryStatus::Queued {
                        crate::runtime_db::transitions::QueueOperation::Requeue
                    } else {
                        crate::runtime_db::transitions::QueueOperation::Settle
                    },
                    mutation: crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                        expected: current_entry,
                        record: proposed_entry.clone(),
                    },
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events: vec![AuditEvent::legacy(
                        "scheduler_execution_recovered",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "message_id": candidate.message_id,
                            "activation_id": candidate.activation_id,
                            "work_item_id": candidate.work_item_id,
                            "reason": candidate.reason,
                        }),
                    )],
                    notify_scheduler: true,
                    fault: None,
                    brief_evidence: Vec::new(),
                },
                &crate::runtime_db::transitions::ExecutionProtocolTransition {
                    bootstrap: None,
                    commands: candidate.proposed_commands.clone(),
                },
                maintenance,
            )?;
        applied |= commit.applied;
    }
    for (candidate, expected_entry, proposed_entry, command) in task_result_claim_recovery {
        let Some(current_entry) = runtime_db
            .queue_entries()
            .recent(Some(agent_id), usize::MAX)?
            .into_iter()
            .find(|entry| entry.message_id == candidate.message_id)
        else {
            return Err(anyhow!(
                "TaskResult claim recovery queue entry disappeared: {}",
                candidate.message_id
            ));
        };
        if &current_entry == proposed_entry {
            continue;
        }
        if &current_entry != expected_entry {
            return Err(anyhow!(
                "TaskResult claim recovery queue fence changed: {}",
                candidate.message_id
            ));
        }
        let commit = runtime_db
            .transitions()
            .commit_scheduler_recovery_with_maintenance(
                &crate::runtime_db::transitions::QueueTransitionCommand {
                    agent_id: agent_id.to_string(),
                    operation: if proposed_entry.status == QueueEntryStatus::Queued {
                        crate::runtime_db::transitions::QueueOperation::Requeue
                    } else {
                        crate::runtime_db::transitions::QueueOperation::Settle
                    },
                    mutation: crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                        expected: expected_entry.clone(),
                        record: proposed_entry.clone(),
                    },
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events: vec![AuditEvent::legacy(
                        "scheduler_task_result_claim_recovered",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "message_id": candidate.message_id,
                            "activation_id": candidate.activation_id,
                            "work_item_id": candidate.work_item_id,
                            "reason": candidate.reason,
                        }),
                    )],
                    notify_scheduler: true,
                    fault: task_result_fault,
                    brief_evidence: Vec::new(),
                },
                &crate::runtime_db::transitions::ExecutionProtocolTransition {
                    bootstrap: None,
                    commands: vec![command.clone()],
                },
                maintenance,
            )?;
        applied |= commit.applied;
        if commit.applied {
            crate::diagnostics::record_unsettled_claim_recovery();
            if proposed_entry.status == QueueEntryStatus::Quarantined {
                crate::diagnostics::record_poison_message_quarantined();
            }
        }
    }
    if !continuation_reconciliation.is_empty() {
        let audit_events = report
            .continuation_reconciliations
            .iter()
            .filter(|candidate| candidate.eligible && candidate.proposed_command.is_some())
            .map(|candidate| {
                AuditEvent::legacy(
                    "work_item_continuation_reconciled",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "continuation_id": candidate.continuation_id,
                        "work_item_id": candidate.work_item_id,
                        "stale_active_work_item_id": candidate.stale_active_work_item_id,
                        "active_work_item_id": candidate.active_work_item_id,
                        "reason": candidate.reason,
                    }),
                )
            })
            .collect::<Vec<_>>();
        match runtime_db
            .transitions()
            .commit_execution_protocol_recovery_plan_with_maintenance(
                agent_id,
                &continuation_reconciliation,
                &audit_events,
                maintenance,
            )?
        {
            crate::runtime_db::transitions::execution_protocol_repository::ExecutionProtocolRecoveryCommitOutcome::Applied(
                changed,
            ) => applied |= changed,
            crate::runtime_db::transitions::execution_protocol_repository::ExecutionProtocolRecoveryCommitOutcome::Rejected {
                reason,
            } => {
                return Err(anyhow!(
                    "continuation reconciliation unexpectedly rejected: {reason}"
                ));
            }
        }
    }
    // Offline recovery observation, not an Active-runtime body admission.
    // Finite history reads this committed Event without live authority.
    let recovery_applied = AuditEvent::legacy(
        "scheduler_recovery_applied",
        serde_json::json!({
            "agent_id": agent_id,
            "changed": applied,
            "backup_policy": backup_policy,
            "backup_created": backup_path.is_some(),
            "backup_path": backup_path,
            "execution_recovery_count": report.candidates.iter().filter(|candidate| candidate.eligible).count(),
            "continuation_reconciliation_count": continuation_reconciliation.len(),
            "task_result_claim_recovery_count": report
                .task_result_claim_recoveries
                .iter()
                .filter(|candidate| candidate.eligible)
                .count(),
        }),
    );
    runtime_db.append_offline_observation_event(agent_id, &recovery_applied)?;
    Ok((usize::from(applied), backup_path))
}

/// Runtime-generated provider-recovery guidance.
///
/// These inputs are produced by the runtime itself; dropping one silently loses
/// work the operator never saw. Operator input keeps its existing settlement.
fn runtime_generated_recovery_input(message: &MessageEnvelope) -> bool {
    message.kind == MessageKind::InternalFollowup
        && message.authority_class == AuthorityClass::RuntimeInstruction
        && matches!(
            &message.origin,
            MessageOrigin::System { subsystem } if subsystem == "model_lineage_recovery"
        )
}

// A canonical activation alone is not permission to repeat a followup
// that may already have delivered independent work.
fn followup_requires_replay_authority(message: &MessageEnvelope) -> bool {
    message.kind == MessageKind::InternalFollowup
        && !runtime_generated_recovery_input(message)
        && !matches!(&message.origin, MessageOrigin::System { subsystem }
            if matches!(subsystem.as_str(), "work_queue" | "task_result_recovery"))
}

/// A work-command lane conflict raised while an input is being dispatched.
///
/// The lane names a live turn; a conflict means the runtime raced its own
/// execution rather than receiving invalid input.
fn is_work_command_lane_conflict(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<crate::runtime_error::RuntimeError>()
            .is_some_and(|error| {
                matches!(
                    error.descriptor().code.as_str(),
                    "work_item_execution_active" | "work_item_execution_binding_stale"
                )
            })
    })
}

fn is_input_evidence_not_prepared(error: &anyhow::Error) -> bool {
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError;
    error.chain().any(|source| {
        matches!(
            source.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(InputEvidenceSnapshotError::NotPreparedYet { .. })
        )
    })
}

fn preserve_input_evidence_not_prepared_context(
    primary: anyhow::Error,
    secondary: anyhow::Error,
    context_prefix: &str,
) -> anyhow::Error {
    if !is_input_evidence_not_prepared(&secondary) && is_input_evidence_not_prepared(&primary) {
        primary.context(format!("{context_prefix} ({secondary:#})"))
    } else {
        secondary.context(format!("{context_prefix} after: {primary}"))
    }
}

fn input_evidence_preparation_settlement_reason(error: &anyhow::Error) -> Option<&'static str> {
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError;
    error.chain().find_map(
        |source| match source.downcast_ref::<InputEvidenceSnapshotError>()? {
            InputEvidenceSnapshotError::NotPreparedYet { .. } => {
                Some("input_evidence_not_prepared")
            }
            InputEvidenceSnapshotError::PreparationFailed { failure, .. } if failure.retryable => {
                Some("input_evidence_preparation_failed")
            }
            _ => None,
        },
    )
}

fn runtime_error_queue_settlement(
    message_kind: &MessageKind,
    runtime_recovery_input: bool,
    error: &anyhow::Error,
) -> (QueueEntryStatus, &'static str) {
    let retry_task_result = matches!(message_kind, MessageKind::TaskResult)
        && error.chain().any(|source| {
            source
                .downcast_ref::<task_state_reducer::TaskTransitionRetryExhausted>()
                .is_some()
        });
    if provider_admission::is_parked_dispatch_rejection(error) {
        (QueueEntryStatus::Interrupted, "provider_dispatch_parked")
    } else if error.chain().any(|source| {
        source
            .downcast_ref::<context_capture::ContextPreparationRetryExhausted>()
            .is_some()
    }) {
        (
            QueueEntryStatus::Interrupted,
            "context_preparation_retry_exhausted",
        )
    } else if let Some(reason) = input_evidence_preparation_settlement_reason(error) {
        (QueueEntryStatus::Interrupted, reason)
    } else if retry_task_result {
        (
            QueueEntryStatus::Interrupted,
            "task_transition_retry_exhausted",
        )
    } else if runtime_recovery_input && is_work_command_lane_conflict(error) {
        (
            QueueEntryStatus::Interrupted,
            "runtime_generated_lane_conflict_requeued",
        )
    } else if error.is::<crate::runtime_error::IdleInputRecoveryRejection>() {
        (QueueEntryStatus::Aborted, "idle_input_recovery_rejected")
    } else {
        (QueueEntryStatus::Aborted, "runtime_error")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ViewImageObservationCacheKey {
    pub(crate) visual_reference_id: String,
    pub(crate) canonical_route: String,
    pub(crate) endpoint_config_identity: String,
    pub(crate) contract_version: String,
    pub(crate) prompt: String,
    pub(crate) observation_schema: String,
    pub(crate) generation_policy: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum BuiltinWebSearchSelectionStatus {
    Selected,
    Disabled,
    Unsupported,
    NotDeclared,
    NotRequested,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct BuiltinWebSearchSelectionDiagnostics {
    status: BuiltinWebSearchSelectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_model_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    advertised_tool_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backend_kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BuiltinWebSearchSelection {
    request: Option<ProviderNativeWebSearchRequest>,
    diagnostics: BuiltinWebSearchSelectionDiagnostics,
}

#[derive(Debug, Clone)]
struct RuntimeAgent {
    #[cfg(test)]
    mutation_owner: mutation_owner::MutationOwner,
    state: AgentState,
    queue: RuntimeQueue,
    current_run_abort: Option<CurrentRunAbortHandle>,
}

impl RuntimeAgent {
    #[cfg(test)]
    fn persist_state(&mut self, storage: &AppStorage) -> Result<()> {
        let started = std::time::Instant::now();
        // Fixture setup bypasses OCC but must not erase pending recovery.
        let result = (|| {
            let root = self
                .mutation_owner
                .capture()?
                .context("fixture has no committed State publication")?;
            storage.write_agent_for_fixture(&self.state)?;
            self.mutation_owner
                .publish_fixture_state(&root, Arc::new(self.state.clone()))?;
            Ok(())
        })();
        if result.is_err() {
            if let Some(state) = self.mutation_owner.state_for_fixture_rollback() {
                self.state = state.as_ref().clone();
            }
        }
        crate::diagnostics::record_storage_persist_state(started.elapsed());
        result
    }
}

#[derive(Debug, Clone)]
struct CurrentRunAbortHandle {
    run_id: String,
    token: CancellationToken,
    reason: Arc<StdMutex<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentRunAbortMode {
    StopAfterAbort,
    IdleAfterAbort,
}

impl CurrentRunAbortMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StopAfterAbort => "stop_after_abort",
            Self::IdleAfterAbort => "idle_after_abort",
        }
    }
}

impl Default for CurrentRunAbortMode {
    fn default() -> Self {
        Self::StopAfterAbort
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentRunAbortRequest {
    pub run_id: Option<String>,
    pub mode: CurrentRunAbortMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentRunAbortOutcome {
    pub agent_id: String,
    pub run_id: String,
    pub mode: CurrentRunAbortMode,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CurrentRunAbortError {
    #[error("agent {agent_id} has no current run to abort")]
    NoCurrentRun { agent_id: String },
    #[error("stale run_id {requested_run_id}; current run is {current_run_id}")]
    StaleRunId {
        requested_run_id: String,
        current_run_id: String,
    },
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("current run aborted: {reason}")]
pub struct CurrentRunAborted {
    pub run_id: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CurrentRunAbortSnapshot {
    pub(crate) run_id: String,
    pub(crate) token: CancellationToken,
    pub(crate) reason: Arc<StdMutex<String>>,
}

impl CurrentRunAbortSnapshot {
    pub(crate) fn reason(&self) -> String {
        self.reason
            .lock()
            .map(|reason| reason.clone())
            .unwrap_or_else(|_| "operator_aborted".into())
    }
}

impl RuntimeHandle {
    /// Legacy reads observe the resident compatibility cache. An absent
    /// publication root (for example after a NoState ACK) still serves the
    /// cached value; the cache is never treated as a Ready publication.
    async fn read_resident_agent<T>(
        &self,
        read: impl FnOnce(&RuntimeAgent) -> T + Send,
    ) -> Result<T> {
        loop {
            let lock_wait = crate::diagnostics::attribution::AGENT_LOCK.start();
            let guard = self.inner.agent.lock().await;
            drop(lock_wait);
            match self.inner.mutation_owner.capture() {
                Ok(_) => return Ok(read(&guard)),
                Err(mutation_owner::MutationOwnerError::NeedsReconcile(_)) => {}
                Err(error) => return Err(error.into()),
            }
            drop(guard);
            // Wait for normal publication without holding the state lock.
            // Unknown outcomes remain fenced rather than borrowing a DB row.
            self.reconcile_posture_observation().await?;
        }
    }

    /// Baseline reads consume the committed State publication itself and fail
    /// closed when its root is missing instead of borrowing the cache.
    async fn read_committed_agent<T>(
        &self,
        read: impl FnOnce(&RuntimeAgent, &AgentState) -> T + Send,
    ) -> Result<T> {
        loop {
            let lock_wait = crate::diagnostics::attribution::AGENT_LOCK.start();
            let guard = self.inner.agent.lock().await;
            drop(lock_wait);
            match self.inner.mutation_owner.capture() {
                Ok(root) => {
                    let root = root.context("loaded agent has no committed State publication")?;
                    return Ok(read(&guard, &root.state));
                }
                Err(mutation_owner::MutationOwnerError::NeedsReconcile(_)) => {}
                Err(error) => return Err(error.into()),
            }
            drop(guard);
            // Wait for normal publication without holding the state lock.
            // Unknown outcomes remain fenced rather than borrowing a DB row.
            self.reconcile_posture_observation().await?;
        }
    }

    pub(super) const BOOTSTRAP_RECONCILE_WAIT_TIMEOUT: std::time::Duration =
        std::time::Duration::from_secs(5);
    pub(super) const BOOTSTRAP_RECONCILE_POLL_INTERVAL: std::time::Duration =
        std::time::Duration::from_millis(20);

    pub(super) fn is_retryable_needs_reconcile(error: &anyhow::Error) -> bool {
        error.chain().any(|source| {
            matches!(
                source.downcast_ref::<mutation_owner::MutationOwnerError>(),
                Some(mutation_owner::MutationOwnerError::NeedsReconcile(_))
            )
        })
    }

    pub(super) fn bootstrap_reconcile_wait_timeout(&self) -> std::time::Duration {
        #[cfg(test)]
        if let Some(timeout) = *self
            .inner
            .bootstrap_reconcile_wait_timeout_override
            .lock()
            .unwrap()
        {
            return timeout;
        }
        Self::BOOTSTRAP_RECONCILE_WAIT_TIMEOUT
    }

    #[cfg(test)]
    pub(crate) fn set_bootstrap_reconcile_wait_timeout_for_test(
        &self,
        timeout: Option<std::time::Duration>,
    ) {
        *self
            .inner
            .bootstrap_reconcile_wait_timeout_override
            .lock()
            .unwrap() = timeout;
    }

    /// Bounded wait for a retryable `NeedsReconcile` (`agent_reconciliation_pending`)
    /// during runtime bootstrap. Both reservation acquisition and reconciliation
    /// polling share `deadline`; once a reservation is acquired, state installation
    /// runs to completion without cancellation. Unrecoverable reconciliation errors
    /// fail immediately, and a persistent `NeedsReconcile` surfaces once the deadline
    /// expires.
    pub(super) async fn reconcile_posture_observation_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        let mut logged = false;
        loop {
            match self
                .reconcile_posture_observation_with_reserve_deadline(deadline)
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) if Self::is_retryable_needs_reconcile(&error) => {
                    let now = tokio::time::Instant::now();
                    if !self.accepts_execution_admission() || now >= deadline {
                        return Err(error);
                    }
                    if !logged {
                        logged = true;
                        tracing::info!(
                            agent_id = %self.inner.mutation_owner.agent_id(),
                            "waiting for pending prior mutation reconciliation during runtime bootstrap"
                        );
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    tokio::time::sleep(remaining.min(Self::BOOTSTRAP_RECONCILE_POLL_INTERVAL))
                        .await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Capture the current published snapshot during bootstrap, waiting boundedly
    /// for any in-flight commit or pending reconciliation to settle before retrying.
    pub(super) async fn capture_published_root_reconciling_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<Option<Arc<resident_state::AgentSnapshot>>> {
        let mut reconciled_once = false;
        loop {
            match self.inner.mutation_owner.capture() {
                Ok(root) => return Ok(root),
                Err(error @ mutation_owner::MutationOwnerError::NeedsReconcile(_)) => {
                    if reconciled_once
                        && (!self.accepts_execution_admission()
                            || tokio::time::Instant::now() >= deadline)
                    {
                        return Err(error.into());
                    }
                    self.reconcile_posture_observation_until(deadline).await?;
                    reconciled_once = true;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.inner.clock.now()
    }

    pub(crate) async fn mark_current_turn_external_side_effect_possible(
        &self,
        tool_name: &str,
        turn_tool_call: Option<(&str, &str)>,
    ) -> Result<()> {
        self.begin_mutation()
            .await?
            .set_current_turn_external_side_effect_possible(tool_name, true, turn_tool_call)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn clear_current_turn_external_side_effect_possible(
        &self,
        tool_name: &str,
        status: &ToolExecutionStatus,
    ) -> Result<()> {
        if !matches!(
            status,
            ToolExecutionStatus::Success | ToolExecutionStatus::Error
        ) || !matches!(
            tool_name,
            crate::tool::names::EXEC_COMMAND | crate::tool::names::EXEC_COMMAND_BATCH
        ) {
            return Ok(());
        }
        self.begin_mutation()
            .await?
            .set_current_turn_external_side_effect_possible(tool_name, false, None)
            .await
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fn take_post_commit_projection_fault(&self) -> Option<PostCommitProjectionFault> {
        self.inner
            .post_commit_projection_faults
            .lock()
            .expect("post-commit projection fault plan lock poisoned")
            .pop_front()
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fn inject_next_post_commit_projection_fault(
        &self,
        fault: PostCommitProjectionFault,
    ) {
        self.inner
            .post_commit_projection_faults
            .lock()
            .expect("post-commit projection fault plan lock poisoned")
            .push_back(fault);
    }

    /// Wake the runtime loop so a known post-commit mutation awaiting derived
    /// publication reconciliation is installed and scheduled without re-submitting.
    pub fn wake_for_post_commit_reconciliation(&self) {
        self.inner.notify.notify_one();
        self.inner.operator_interjection_notify.notify_waiters();
    }

    /// Arm a one-shot fault in a post-commit step of the next timer creation.
    #[cfg(any(test, feature = "http-test-support"))]
    pub fn fail_next_timer_creation_for_test(&self, fault: waiting::TimerCreationFault) {
        self.inner
            .timer_creation_faults
            .lock()
            .expect("timer creation fault lock poisoned")
            .push_back(fault);
    }

    /// Consume an armed request-audit fault on behalf of an interface layer.
    #[cfg(any(test, feature = "http-test-support"))]
    pub fn take_timer_request_audit_fault_for_test(&self) -> bool {
        self.take_timer_creation_fault(waiting::TimerCreationFault::RequestAudit)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    fn take_timer_creation_fault(&self, fault: waiting::TimerCreationFault) -> bool {
        let mut faults = self
            .inner
            .timer_creation_faults
            .lock()
            .expect("timer creation fault lock poisoned");
        let Some(index) = faults.iter().position(|armed| *armed == fault) else {
            return false;
        };
        faults.remove(index);
        true
    }

    fn take_transition_fault(&self) -> Option<TransitionFaultPoint> {
        self.inner
            .transition_faults
            .lock()
            .expect("transition fault plan lock poisoned")
            .pop_front()
    }

    fn take_terminal_transition_fault(&self) -> Option<TransitionFaultPoint> {
        #[cfg(test)]
        if let Some(fault) = self
            .inner
            .terminal_transition_faults
            .lock()
            .expect("terminal transition fault plan lock poisoned")
            .pop_front()
        {
            return Some(fault);
        }
        self.take_transition_fault()
    }

    fn take_claim_transition_fault(&self) -> Option<TransitionFaultPoint> {
        #[cfg(test)]
        if let Some(fault) = self
            .inner
            .claim_transition_faults
            .lock()
            .expect("claim transition fault plan lock poisoned")
            .pop_front()
        {
            return Some(fault);
        }
        self.take_transition_fault()
    }

    pub(super) fn inject_next_acceptance_transition_fault(
        &self,
        fault: TransitionFaultPoint,
    ) -> Result<()> {
        require_scheduler_acceptance_fixtures_enabled()?;
        self.inject_next_transition_fault_unchecked(fault)
    }

    #[cfg(test)]
    pub(crate) fn inject_next_transition_fault(&self, fault: TransitionFaultPoint) {
        self.inject_next_transition_fault_unchecked(fault)
            .expect("a transition fault is already armed for this runtime fixture");
    }

    #[cfg(test)]
    pub(crate) fn inject_next_terminal_transition_fault(&self, fault: TransitionFaultPoint) {
        let mut faults = self
            .inner
            .terminal_transition_faults
            .lock()
            .expect("terminal transition fault plan lock poisoned");
        assert!(
            faults.is_empty(),
            "a terminal transition fault is already armed"
        );
        faults.push_back(fault);
    }

    #[cfg(test)]
    fn trace_terminal_settlement(&self, step: TerminalSettlementStep) {
        if let Some(trace) = self
            .inner
            .terminal_settlement_trace
            .lock()
            .expect("terminal settlement trace lock poisoned")
            .as_mut()
        {
            trace.push(step);
        }
    }

    #[cfg(test)]
    pub(crate) fn inject_next_claim_transition_fault(&self, fault: TransitionFaultPoint) {
        let mut faults = self
            .inner
            .claim_transition_faults
            .lock()
            .expect("claim transition fault plan lock poisoned");
        assert!(
            faults.is_empty(),
            "a claim transition fault is already armed"
        );
        faults.push_back(fault);
    }

    #[cfg(test)]
    pub(crate) fn inject_completion_binding_replacement_before_commit(
        &self,
        binding: WorkItemExecutionBinding,
    ) {
        let mut replacement = self
            .inner
            .completion_binding_replacement
            .lock()
            .expect("completion binding replacement lock poisoned");
        assert!(
            replacement.replace(binding).is_none(),
            "a completion binding replacement is already armed"
        );
    }

    #[cfg(test)]
    async fn apply_completion_binding_replacement_before_commit(&self) -> Result<()> {
        let replacement = self
            .inner
            .completion_binding_replacement
            .lock()
            .expect("completion binding replacement lock poisoned")
            .take();
        let Some(binding) = replacement else {
            return Ok(());
        };
        let mut guard = self.begin_mutation().await?;
        guard.state.current_execution_binding = Some(binding);
        guard.persist_state(&self.inner.storage).await
    }

    pub(crate) fn inject_next_transition_fault_unchecked(
        &self,
        fault: TransitionFaultPoint,
    ) -> Result<()> {
        let mut faults = self
            .inner
            .transition_faults
            .lock()
            .expect("transition fault plan lock poisoned");
        if !faults.is_empty() {
            return Err(anyhow!(
                "a transition fault is already armed for this runtime fixture"
            ));
        }
        faults.push_back(fault);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn inject_runtime_loop_failure_after_next_claim(&self) {
        self.inner
            .fail_after_next_runtime_claim
            .store(true, Ordering::SeqCst);
        self.inner.notify.notify_one();
    }

    #[cfg(all(test, holon_lib_test_shard = "d"))]
    pub(crate) fn inject_operator_dispatch_reader_failure(&self, after_provider: bool) {
        *self.inner.operator_dispatch_reader_failure.lock().unwrap() = Some(after_provider);
    }

    #[cfg(all(test, holon_lib_test_shard = "d"))]
    fn check_operator_dispatch_reader_failure(&self, after_provider: bool) -> Result<()> {
        let mut fault = self.inner.operator_dispatch_reader_failure.lock().unwrap();
        if *fault == Some(after_provider) {
            fault.take();
            return Err(crate::runtime_db::RuntimeDbRetryableError::new(
                "reader pool checkout",
                std::path::Path::new("fixture.sqlite"),
                "injected operator dispatch checkout timeout",
            )
            .into());
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn inject_non_retryable_runtime_loop_failure_after_next_claim(&self) {
        self.inner
            .fail_non_retryable_after_next_runtime_claim
            .store(true, Ordering::SeqCst);
        self.inner.notify.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn arm_terminal_tool_interjection_checkpoint(&self) {
        assert!(
            !self
                .inner
                .terminal_tool_interjection_checkpoint
                .armed
                .swap(true, Ordering::SeqCst),
            "terminal tool interjection checkpoint is already armed"
        );
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_terminal_tool_interjection_checkpoint(&self) {
        self.inner
            .terminal_tool_interjection_checkpoint
            .reached
            .notified()
            .await;
    }

    #[cfg(test)]
    pub(crate) fn release_terminal_tool_interjection_checkpoint(&self) {
        self.inner
            .terminal_tool_interjection_checkpoint
            .release
            .notify_one();
    }

    #[cfg(test)]
    async fn pause_at_terminal_tool_interjection_checkpoint(&self) {
        let checkpoint = &self.inner.terminal_tool_interjection_checkpoint;
        if checkpoint.armed.swap(false, Ordering::SeqCst) {
            checkpoint.reached.notify_one();
            checkpoint.release.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn inject_claim_work_item_plan_status_before_commit(
        &self,
        work_item_id: String,
        plan_status: crate::types::WorkItemPlanStatus,
    ) {
        let mut injected = self
            .inner
            .claim_work_item_plan_status_before_commit
            .lock()
            .expect("claim WorkItem mutation lock poisoned");
        assert!(
            injected.replace((work_item_id, plan_status)).is_none(),
            "a claim WorkItem mutation is already armed"
        );
    }

    #[cfg(test)]
    fn take_claim_work_item_plan_status_before_commit(
        &self,
    ) -> Option<(String, crate::types::WorkItemPlanStatus)> {
        self.inner
            .claim_work_item_plan_status_before_commit
            .lock()
            .expect("claim WorkItem mutation lock poisoned")
            .take()
    }

    pub(super) fn take_transition_warnings(&self) -> Vec<PostCommitWarning> {
        std::mem::take(
            &mut *self
                .inner
                .transition_warnings
                .lock()
                .expect("transition warning lock poisoned"),
        )
    }

    pub(crate) async fn apply_transition_commit(
        &self,
        commit: TransitionCommit,
    ) -> TransitionApplyResult {
        if !commit.applied {
            return TransitionApplyResult::default();
        }
        Box::pin(self.apply_transition_notifications(&commit.effects)).await
    }

    async fn apply_transition_notifications(
        &self,
        effects: &crate::runtime_db::transitions::PostCommitEffects,
    ) -> TransitionApplyResult {
        #[cfg(test)]
        {
            let checkpoint = self
                .inner
                .transition_notifications_checkpoint
                .lock()
                .expect("transition notification checkpoint lock poisoned")
                .take();
            if let Some(checkpoint) = checkpoint {
                checkpoint.reached.notify_one();
                checkpoint.release.notified().await;
            }
        }
        let mut warnings = Vec::new();
        if effects.fault == Some(TransitionFaultPoint::BeforeEventPublication) {
            warnings.push(PostCommitWarning {
                effect: "event_publication",
                message: "injected runtime transition post-commit fault".into(),
            });
        } else {
            warnings.extend(self.inner.storage.publish_transition_events(effects));
        }
        warnings.extend(self.inner.storage.notify_transition_memory_index(effects));
        if let Some(record) = effects.task_result_wake.as_ref() {
            if let Some(bridge) = self.inner.host_bridge.as_ref() {
                let target = crate::host::TaskResultWakeTarget {
                    agent_id: record.agent_id.clone(),
                    record: record.clone(),
                };
                if bridge.notify_task_result_settlement(&target)
                    != crate::host::task_result_wake::TaskResultWakeNotification::Queued
                {
                    warnings.push(PostCommitWarning {
                        effect: "task_result_wake",
                        message:
                            "task result wake could not be queued; durable result remains unsettled"
                                .into(),
                    });
                }
            } else {
                warnings.push(PostCommitWarning {
                    effect: "task_result_wake",
                    message:
                        "task result wake has no host bridge; durable result remains unsettled"
                            .into(),
                });
            }
        }
        if effects.notify_scheduler {
            if effects.fault == Some(TransitionFaultPoint::BeforeSchedulerNotification) {
                warnings.push(PostCommitWarning {
                    effect: "scheduler_notification",
                    message: "injected runtime transition post-commit fault".into(),
                });
            } else {
                self.inner.notify.notify_one();
            }
        }
        let result = TransitionApplyResult {
            applied: true,
            warnings,
        };
        for warning in &result.warnings {
            tracing::warn!(
                effect = warning.effect,
                error = %warning.message,
                "runtime transition committed with post-commit warning"
            );
        }
        self.inner
            .transition_warnings
            .lock()
            .expect("transition warning lock poisoned")
            .extend(result.warnings.iter().cloned());
        result
    }

    pub(crate) fn work_item_written_event(
        &self,
        action: &str,
        record: &crate::types::WorkItemRecord,
        extra: Value,
    ) -> AuditEvent {
        self.work_item_written_event_with_readiness(action, record, record.readiness(), extra)
    }

    pub(crate) fn work_item_written_event_with_readiness(
        &self,
        action: &str,
        record: &crate::types::WorkItemRecord,
        readiness: crate::types::WorkItemReadiness,
        extra: Value,
    ) -> AuditEvent {
        let payload =
            WorkItemLifecycleAuditEvent::from_work_item_with_readiness(action, record, readiness);
        let mut event = AuditEvent::typed(RuntimeEventKind::WorkItemWritten, &payload)
            .expect("work item lifecycle payload must serialize");
        if let (Some(payload), Some(extra)) = (event.data.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                payload.insert(key.clone(), value.clone());
            }
        }
        event
    }

    pub(crate) fn work_item_plan_artifact_refreshed_event(
        &self,
        record: &crate::types::WorkItemRecord,
    ) -> Option<AuditEvent> {
        let Some(artifact) = record.plan_artifact.as_ref() else {
            return None;
        };
        Some(AuditEvent::legacy(
            "work_item_plan_artifact_refreshed",
            serde_json::json!({
                "work_item_id": record.id,
                "revision": record.revision,
                "plan_artifact_path": artifact.path,
                "plan_artifact_hash": artifact.hash,
                "plan_artifact_bytes": artifact.bytes,
                "plan_artifact_updated_at": artifact.updated_at,
                "preview_complete": artifact.preview_complete,
            }),
        ))
    }
}

impl RuntimeHandle {
    pub(crate) async fn update_agent_state<F>(&self, mutate: F) -> Result<AgentState>
    where
        F: FnOnce(&mut AgentState) -> Result<()>,
    {
        let mut guard = self.begin_mutation().await?;
        mutate(&mut guard.state)?;
        guard.persist_state(&self.inner.storage).await?;
        Ok(guard.state.clone())
    }

    fn build_execution_root_id(
        workspace_id: &str,
        projection_kind: WorkspaceProjectionKind,
        execution_root: &Path,
    ) -> Result<String> {
        workspace::build_execution_root_id(workspace_id, projection_kind, execution_root)
    }

    fn agent_home_workspace_entry(data_dir: &Path, agent_id: &str) -> crate::types::WorkspaceEntry {
        workspace::agent_home_workspace_entry(data_dir, agent_id)
    }

    pub fn storage(&self) -> &AppStorage {
        &self.inner.storage
    }

    pub fn runtime_db(&self) -> &crate::runtime_db::RuntimeDb {
        &self.inner.runtime_db
    }

    pub fn object_query_cache(&self) -> Arc<crate::object_query_cache::ObjectQueryCache> {
        self.inner.object_query_cache.clone()
    }

    pub fn poll_activity_marker(&self) -> Result<PollActivityMarker> {
        self.inner.storage.poll_activity_marker()
    }

    pub async fn abort_current_run(
        &self,
        request: CurrentRunAbortRequest,
    ) -> Result<CurrentRunAbortOutcome> {
        let mut guard = self.begin_mutation().await?;
        let agent_id = guard.state.id.clone();
        let Some(handle) = guard.current_run_abort.as_ref().cloned() else {
            return Err(CurrentRunAbortError::NoCurrentRun { agent_id }.into());
        };
        if let Some(expected_run_id) = request.run_id.as_deref() {
            if expected_run_id != handle.run_id {
                return Err(CurrentRunAbortError::StaleRunId {
                    requested_run_id: expected_run_id.to_string(),
                    current_run_id: handle.run_id.clone(),
                }
                .into());
            }
        }

        let lease = self
            .inner
            .control_cancellations
            .run_for(&handle.run_id)
            .context("current-run abort requires its original cancellation lease")?;
        let abort_intent = crate::runtime_db::current_run_abort::CurrentRunAbortIntent {
            agent_id: agent_id.clone(),
            identity_incarnation: self.inner.identity_incarnation,
            owner_epoch: self.instance_owner_epoch(),
            run_id: handle.run_id.clone(),
            runtime_lease_id: lease.lease_id().to_owned(),
            activation_id: lease.activation_id().map(ToOwned::to_owned),
            source_message_id: lease.source_message_id().to_owned(),
            turn_id: guard.state.current_turn_id.clone(),
            stop_after_abort: request.mode == CurrentRunAbortMode::StopAfterAbort,
            requested_at: self.now(),
        };
        // The abort intent ends the run, not the Turn. Its producer still
        // needs the original execution binding to settle the queue terminal.
        match request.mode {
            CurrentRunAbortMode::StopAfterAbort => {
                scheduler::apply_stop_status_projection(&mut guard.state);
            }
            // Turn-scoped interrupt: the agent stays awake so the operator can
            // immediately submit the next prompt without a lifecycle start.
            CurrentRunAbortMode::IdleAfterAbort => {
                scheduler::apply_idle_status_projection(&mut guard.state, &self.inner.storage)?;
                guard.state.current_run_id = None;
            }
        }
        guard.defer_abort_current_run("operator_aborted");
        guard.persist_current_run_abort(abort_intent).await?;
        drop(guard);

        self.append_original_audit_event(AuditEvent::legacy(
            "current_run_aborted",
            serde_json::json!({
                "agent_id": agent_id,
                "run_id": handle.run_id,
                "mode": request.mode.as_str(),
                "reason": "operator_aborted",
            }),
        ))
        .await?;
        self.inner.notify.notify_waiters();
        Ok(CurrentRunAbortOutcome {
            agent_id,
            run_id: handle.run_id,
            mode: request.mode,
        })
    }

    pub(crate) async fn current_run_abort_token(&self) -> Option<CurrentRunAbortSnapshot> {
        let guard = self.inner.agent.lock().await;
        guard
            .current_run_abort
            .as_ref()
            .map(|handle| CurrentRunAbortSnapshot {
                run_id: handle.run_id.clone(),
                token: handle.token.clone(),
                reason: handle.reason.clone(),
            })
    }

    pub fn all_events(&self) -> Result<Vec<AuditEvent>> {
        self.inner.storage.read_recent_events(usize::MAX)
    }

    pub fn all_messages(&self) -> Result<Vec<MessageEnvelope>> {
        self.inner.storage.read_all_messages()
    }

    pub fn all_tool_executions(&self) -> Result<Vec<ToolExecutionRecord>> {
        self.inner.storage.read_recent_tool_executions(usize::MAX)
    }

    pub async fn latest_task_records_snapshot(&self) -> Result<Vec<TaskRecord>> {
        // Full-history callers still use the explicit durable API until their
        // session/output selection frontiers join the qualified Task domain.
        let mut tasks = self.inner.storage.latest_task_records()?;
        tasks.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
        Ok(tasks)
    }

    pub fn agent_home(&self) -> PathBuf {
        self.inner.storage.data_dir().to_path_buf()
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.execution_root_sync()
    }

    pub(crate) fn system(&self) -> Arc<LocalSystem> {
        self.inner.system.clone()
    }

    pub(crate) fn web_config(&self) -> WebConfig {
        self.inner.config_snapshot.load().web_config.clone()
    }

    /// Effective WebSearch tool configuration: the snapshot web config plus
    /// standalone native search entries derived from authenticated model
    /// providers. Explicit `web.providers` entries win over derived entries,
    /// and the returned id set marks which entries were derived. Only the
    /// WebSearch tool surface uses this view; session builtin search and
    /// WebFetch keep the raw web config.
    pub(crate) fn web_search_tool_config(&self) -> (WebConfig, std::collections::BTreeSet<String>) {
        let snap = self.inner.config_snapshot.load();
        let mut web_config = snap.web_config.clone();
        let mut derived_ids = std::collections::BTreeSet::new();
        if let Some(reconfig) = snap.provider_reconfig.as_ref() {
            for (id, provider) in crate::web::derived_native_search_providers(
                &web_config,
                &reconfig.config.providers,
                &reconfig.config.validated_model_overrides,
            ) {
                if web_config.providers.contains_key(&id) {
                    continue;
                }
                derived_ids.insert(id.clone());
                web_config.providers.insert(id, provider);
            }
            for (id, provider) in crate::web::derived_standalone_search_providers(
                &web_config,
                &reconfig.config.providers,
            ) {
                if web_config.providers.contains_key(&id) {
                    continue;
                }
                derived_ids.insert(id.clone());
                // Discovery is explicit-only: keep the derived id out of the
                // default, `auto`, and `aggregate` candidate chain while it
                // stays listable and callable by name.
                web_config.search.derived_providers.insert(id.clone());
                web_config.providers.insert(id, provider);
            }
        }
        (web_config, derived_ids)
    }

    /// Dispatch one standalone native web search through the model route
    /// bound to a native WebSearch provider. The route is resolved per call;
    /// no candidate or credential state is cached here.
    pub(crate) async fn dispatch_native_web_search(
        &self,
        provider_id: &str,
        model_route: &str,
        query: &str,
        max_results: usize,
    ) -> std::result::Result<
        Vec<crate::web::search::WebSearchResult>,
        crate::web::search::WebSearchNativeDispatchError,
    > {
        use crate::web::search::WebSearchNativeDispatchError;

        let unavailable = |message: String| WebSearchNativeDispatchError {
            kind: "provider_unavailable",
            message,
            recovery_hint: None,
        };
        let route_ref =
            crate::config::ModelRouteRef::parse_compatible(model_route).map_err(|error| {
                unavailable(format!(
                    "model_route `{model_route}` cannot be parsed: {error}"
                ))
            })?;
        let provider = {
            let snap = self.inner.config_snapshot.load();
            let reconfig = snap.provider_reconfig.as_ref().ok_or_else(|| {
                unavailable("host provider configuration is unavailable".to_string())
            })?;
            crate::provider::build_candidate_with_catalog(
                &reconfig.config,
                &snap.model_catalog,
                &route_ref,
            )
            .map_err(|error| {
                unavailable(format!(
                    "model_route `{model_route}` cannot be resolved: {error}"
                ))
            })?
            .provider
        };
        let capability = provider.builtin_web_search().ok_or_else(|| {
            unavailable(format!(
                "model route `{model_route}` does not declare builtin web search"
            ))
        })?;
        if !matches!(
            capability.kind,
            crate::provider::ProviderNativeWebSearchKind::OpenAi
                | crate::provider::ProviderNativeWebSearchKind::Gemini
        ) {
            return Err(unavailable(format!(
                "model route `{model_route}` declares {:?} native web search, which has no standalone dispatch in this Holon version",
                capability.kind
            )));
        }
        let request = crate::provider::ProviderNativeWebSearchRequest {
            kind: capability.kind,
            provider_id: capability.provider_id.clone(),
            provider_model_ref: capability.provider_model_ref.clone(),
            advertised_tool_type: capability.advertised_tool_type.clone(),
            backend_kind: capability.backend_kind.clone(),
            max_results: Some(max_results.max(1)),
        };
        let outcome = provider
            .native_web_search(request, query)
            .await
            .map_err(|failure| WebSearchNativeDispatchError {
                kind: failure.error_kind,
                message: failure.message,
                recovery_hint: None,
            })?;
        if !outcome.search_executed {
            if outcome.output_budget_exhausted {
                return Err(WebSearchNativeDispatchError {
                    kind: "search_truncated",
                    message: "upstream stopped on the output token budget before the web search evidence appeared"
                        .to_string(),
                    recovery_hint: Some(
                        "raise the model route output budget or shorten the search query",
                    ),
                });
            }
            return Err(WebSearchNativeDispatchError {
                kind: "search_not_executed",
                message: "upstream completed without evidence that the web search tool ran"
                    .to_string(),
                recovery_hint: Some(
                    "retry with a different query or bind a model route that supports server-side web search",
                ),
            });
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut results = Vec::new();
        for citation in outcome.citations {
            // Dedupe on the canonical URL so one page cited with different
            // fragments occupies a single result slot; the original citation
            // URL is kept in the returned result.
            let dedupe_key = holon_web_retrieval::search::canonical_search_url_key(&citation.url);
            if !seen.insert(dedupe_key) {
                continue;
            }
            results.push(crate::web::search::WebSearchResult {
                title: citation
                    .title
                    .clone()
                    .unwrap_or_else(|| citation.url.clone()),
                url: citation.url.clone(),
                snippet: None,
                source: provider_id.to_string(),
                published_at: None,
                canonical_url: None,
                display_url: None,
                rank: None,
                language: None,
                region: None,
                metadata: None,
            });
            if results.len() >= max_results {
                break;
            }
        }
        Ok(results)
    }

    #[cfg(test)]
    pub(crate) fn has_provider_reconfig(&self) -> bool {
        self.inner
            .config_snapshot
            .load()
            .provider_reconfig
            .is_some()
    }

    pub(crate) fn advisory_decision_tool_config(&self) -> (bool, Option<usize>, u64, f32) {
        let snap = self.inner.config_snapshot.load();
        (
            snap.decision_tool_enabled,
            snap.decision_tool_max_calls_per_turn,
            snap.decision_tool_timeout_ms,
            snap.decision_tool_min_confidence,
        )
    }

    pub async fn execute_advisory_decision(
        &self,
        request: decision_core::DecisionRequest<Value, Value>,
    ) -> Result<(decision_core::DecisionResponse<Value>, String, String)> {
        let snap = self.inner.config_snapshot.load();
        let reconfig = snap
            .provider_reconfig
            .as_ref()
            .ok_or_else(|| anyhow!("Decision provider configuration is unavailable"))?;
        let executor =
            decision_openai::AdvisoryDecisionExecutor::from_app_config(&reconfig.config)?
                .ok_or_else(|| anyhow!("Decision provider is disabled"))?;
        let provider = executor.provider().to_string();
        let model = executor.model().to_string();
        let response = executor
            .decide(request)
            .await
            .map_err(|error| anyhow!(error.to_string()))?;
        Ok((response, provider, model))
    }

    pub(crate) fn x_search_config(&self) -> Option<crate::config::XSearchRuntimeConfig> {
        self.inner.config_snapshot.load().x_search_config.clone()
    }

    fn user_home(&self) -> Option<PathBuf> {
        self.inner.config_snapshot.load().user_home_dir.clone()
    }

    fn fallback_identity_view(&self, agent_id: &str) -> AgentIdentityView {
        let kind = if agent_id == self.inner.default_agent_id {
            AgentKind::Default
        } else {
            AgentKind::Named
        };
        AgentIdentityView {
            agent_id: agent_id.to_string(),
            name: None,
            kind,
            visibility: crate::types::AgentVisibility::Public,
            ownership: crate::types::AgentOwnership::SelfOwned,
            profile_preset: crate::types::AgentProfilePreset::PublicNamed,
            can_rename: true,
            status: crate::types::AgentRegistryStatus::Active,
            is_default_agent: agent_id == self.inner.default_agent_id,
            incarnation: 1,
            parent_agent_id: None,
            lineage_parent_agent_id: None,
            delegated_from_task_id: None,
        }
    }

    pub(crate) async fn agent_identity_view(&self) -> Result<AgentIdentityView> {
        let agent_id = self.agent_id().await?;
        if let Some(bridge) = self.inner.host_bridge.as_ref() {
            if let Some(identity) = bridge.identity_for_agent(&agent_id).await? {
                return Ok(AgentIdentityView::from_record(
                    &identity,
                    &self.inner.default_agent_id,
                ));
            }
        }
        Ok(self.fallback_identity_view(&agent_id))
    }

    pub(crate) async fn agent_capability_policy(
        &self,
    ) -> Result<Option<crate::types::AgentCapabilityPolicyRecord>> {
        let agent_id = self.agent_id().await?;
        let Some(bridge) = self.inner.host_bridge.as_ref() else {
            return Ok(None);
        };
        Ok(bridge
            .canonical_relations_for_agent(&agent_id)
            .await?
            .and_then(|relations| relations.capability_policy))
    }

    /// Control-plane gate for agent-caller external trigger management: the
    /// agent's capability policy must admit the `ExternalTrigger` family.
    /// Agents without a stored policy stay unrestricted, matching tool
    /// gating semantics.
    pub async fn allows_external_trigger_capability(&self) -> Result<bool> {
        Ok(self.agent_capability_policy().await?.is_none_or(|policy| {
            policy.allows(crate::types::AgentCapabilityFamily::ExternalTrigger)
        }))
    }

    fn skill_visibility(&self, identity: &AgentIdentityView) -> SkillVisibility {
        if identity.kind == AgentKind::Default {
            SkillVisibility::DefaultAgent
        } else {
            SkillVisibility::NonDefaultAgent
        }
    }

    pub(crate) async fn inherit_from_parent_state(&self, parent_state: &AgentState) -> Result<()> {
        let next_state = {
            let guard = self.inner.agent.lock().await;
            let mut next_state = guard.state.clone();
            next_state.attached_workspaces =
                workspace::inherited_attached_workspaces_for_agent(parent_state, &next_state.id);
            next_state.active_workspace_entry = parent_state.active_workspace_entry.clone();
            next_state.worktree_session = parent_state.worktree_session.clone();
            workspace::canonicalize_agent_home_bindings(
                &mut next_state,
                self.inner.storage.data_dir(),
                &guard.state.id,
            )?;
            if let Some(entry) = next_state.active_workspace_entry.as_ref().filter(|entry| {
                entry.workspace_id == AGENT_HOME_WORKSPACE_ID
                    || entry.workspace_id.starts_with("agent_home:")
            }) {
                let access_mode = entry.access_mode;
                next_state.active_workspace_entry =
                    Some(workspace::canonical_agent_home_active_entry(
                        self.inner.storage.data_dir(),
                        &guard.state.id,
                        access_mode,
                    )?);
                next_state.worktree_session = None;
            }
            next_state.execution_profile = parent_state.execution_profile.clone();
            next_state.model_override = parent_state.model_override.clone();
            next_state.model_override_reasoning_effort =
                parent_state.model_override_reasoning_effort.clone();
            next_state.model_override_service_tier = parent_state.model_override_service_tier;
            next_state
        };
        if self
            .inner
            .config_snapshot
            .load()
            .provider_reconfig
            .is_some()
        {
            self.reconfigure_provider_for_state(&next_state).await?;
        }
        self.update_agent_state(|state| {
            state.attached_workspaces = next_state.attached_workspaces;
            state.active_workspace_entry = next_state.active_workspace_entry;
            state.worktree_session = next_state.worktree_session;
            state.execution_profile = next_state.execution_profile;
            state.model_override = next_state.model_override;
            state.model_override_reasoning_effort = next_state.model_override_reasoning_effort;
            state.model_override_service_tier = next_state.model_override_service_tier;
            Ok(())
        })
        .await?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn inherit_attached_workspaces_from_parent_state(
        &self,
        parent_state: &AgentState,
    ) -> Result<()> {
        let next_state = {
            let guard = self.inner.agent.lock().await;
            let mut next_state = guard.state.clone();
            next_state.attached_workspaces =
                workspace::inherited_attached_workspaces_for_agent(parent_state, &next_state.id);
            next_state.active_workspace_entry = None;
            next_state.worktree_session = None;
            workspace::canonicalize_agent_home_bindings(
                &mut next_state,
                self.inner.storage.data_dir(),
                &guard.state.id,
            )?;
            next_state.execution_profile = parent_state.execution_profile.clone();
            next_state.model_override = parent_state.model_override.clone();
            next_state.model_override_reasoning_effort =
                parent_state.model_override_reasoning_effort.clone();
            next_state.model_override_service_tier = parent_state.model_override_service_tier;
            next_state
        };
        if self
            .inner
            .config_snapshot
            .load()
            .provider_reconfig
            .is_some()
        {
            self.reconfigure_provider_for_state(&next_state).await?;
        }
        self.update_agent_state(|state| {
            state.attached_workspaces = next_state.attached_workspaces;
            state.active_workspace_entry = next_state.active_workspace_entry;
            state.worktree_session = next_state.worktree_session;
            state.execution_profile = next_state.execution_profile;
            state.model_override = next_state.model_override;
            state.model_override_reasoning_effort = next_state.model_override_reasoning_effort;
            state.model_override_service_tier = next_state.model_override_service_tier;
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn apply_bootstrap_workspace_state(
        &self,
        attached_workspaces: Vec<String>,
        execution_profile: ExecutionProfile,
        model_override: Option<crate::config::ModelRouteRef>,
        model_override_reasoning_effort: Option<String>,
        model_override_service_tier: Option<crate::config::ServiceTier>,
    ) -> Result<()> {
        let next_state = {
            let guard = self.inner.agent.lock().await;
            let mut next_state = guard.state.clone();
            next_state.attached_workspaces = attached_workspaces;
            next_state.active_workspace_entry = None;
            next_state.worktree_session = None;
            workspace::canonicalize_agent_home_bindings(
                &mut next_state,
                self.inner.storage.data_dir(),
                &guard.state.id,
            )?;
            next_state.execution_profile = execution_profile;
            next_state.model_override = model_override;
            next_state.model_override_reasoning_effort = model_override_reasoning_effort;
            next_state.model_override_service_tier = model_override_service_tier;
            next_state
        };
        if self
            .inner
            .config_snapshot
            .load()
            .provider_reconfig
            .is_some()
        {
            self.reconfigure_provider_for_state(&next_state).await?;
        }
        self.update_agent_state(|state| {
            state.attached_workspaces = next_state.attached_workspaces;
            state.active_workspace_entry = next_state.active_workspace_entry;
            state.worktree_session = next_state.worktree_session;
            state.execution_profile = next_state.execution_profile;
            state.model_override = next_state.model_override;
            state.model_override_reasoning_effort = next_state.model_override_reasoning_effort;
            state.model_override_service_tier = next_state.model_override_service_tier;
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn workspace_view(&self) -> Result<WorkspaceView> {
        let guard = self.inner.agent.lock().await;
        self.workspace_view_from_state(&guard.state)
    }

    pub(crate) fn workspace_view_for_root(
        &self,
        execution_root: PathBuf,
        cwd: PathBuf,
        worktree_root: Option<PathBuf>,
    ) -> Result<WorkspaceView> {
        workspace::workspace_view_for_root(&self.inner.storage, execution_root, cwd, worktree_root)
    }

    /// Registered execution roots for the given workspaces. Used to populate
    /// execution snapshots so historical `workspace://` references with
    /// `?root=` parameters can still be resolved.
    #[cfg(test)]
    pub(crate) fn execution_root_refs_for_workspaces(
        &self,
        workspace_ids: &[String],
    ) -> Vec<crate::system::ExecutionRootRef> {
        let repo = self.inner.runtime_db.execution_root_entries();
        let mut roots = Vec::new();
        for ws_id in workspace_ids {
            if let Ok(entries) = repo.active_for_workspace(ws_id) {
                for entry in entries {
                    roots.push(crate::system::ExecutionRootRef {
                        execution_root_id: entry.execution_root_id,
                        workspace_id: entry.workspace_id,
                        filesystem_path: entry.filesystem_path,
                    });
                }
            }
        }
        roots
    }

    fn workspace_view_from_state(&self, state: &AgentState) -> Result<WorkspaceView> {
        workspace::workspace_view_from_state(state, self.inner.storage.data_dir().to_path_buf())
    }

    #[cfg(test)]
    fn execution_snapshot_for_view(
        &self,
        profile: crate::system::ExecutionProfile,
        workspace: &WorkspaceView,
        attached_workspace_ids: &[String],
    ) -> ExecutionSnapshot {
        let mut snapshot = workspace::execution_snapshot_for_view(
            profile,
            workspace,
            attached_workspace_ids,
            &self.inner.storage,
        );
        // Populate execution_roots from the runtime DB registry for all
        // attached workspaces, so the provider turn resolver can resolve
        // historical `?root=` parameters in workspace:// URIs.
        snapshot.execution_roots = self.execution_root_refs_for_workspaces(attached_workspace_ids);
        snapshot
    }

    fn workspace_anchor_for_state_ref<'a>(&self, state: &'a AgentState) -> Option<&'a Path> {
        workspace::workspace_anchor_for_state_ref(state)
    }

    fn execution_root_sync(&self) -> PathBuf {
        workspace::execution_root_sync(&self.inner.storage)
    }

    pub async fn effective_execution(
        &self,
        scope: ExecutionScopeKind,
    ) -> Result<EffectiveExecution> {
        let guard = self.inner.agent.lock().await;
        let profile = guard.state.execution_profile.clone();
        let attached_workspace_ids = guard.state.attached_workspaces.clone();
        drop(guard);
        let workspace = self.workspace_view().await?;
        Ok(workspace::build_effective_execution(
            &self.inner.storage,
            scope,
            profile,
            workspace,
            &attached_workspace_ids,
        ))
    }

    pub(crate) async fn effective_execution_for_workspace(
        &self,
        scope: ExecutionScopeKind,
        workspace: WorkspaceView,
    ) -> Result<EffectiveExecution> {
        let guard = self.inner.agent.lock().await;
        let profile = guard.state.execution_profile.clone();
        let attached_workspace_ids = guard.state.attached_workspaces.clone();
        drop(guard);
        Ok(workspace::build_effective_execution(
            &self.inner.storage,
            scope,
            profile,
            workspace,
            &attached_workspace_ids,
        ))
    }

    pub async fn execution_snapshot(&self) -> Result<ExecutionSnapshot> {
        Ok(self
            .effective_execution(ExecutionScopeKind::AgentTurn)
            .await?
            .snapshot())
    }

    #[cfg(test)]
    pub(crate) async fn loaded_agents_md(&self) -> Result<crate::types::LoadedAgentsMd> {
        let guard = self.inner.agent.lock().await;
        load_agents_md(
            self.user_home().as_deref(),
            self.agent_home().as_path(),
            self.workspace_anchor_for_state_ref(&guard.state),
        )
    }

    #[cfg(test)]
    pub(crate) async fn skills_runtime_view(
        &self,
        identity: &AgentIdentityView,
    ) -> Result<SkillsRuntimeView> {
        let guard = self.inner.agent.lock().await;
        self.skills_runtime_view_for_state(&guard.state, identity)
            .await
    }

    pub(crate) async fn skills_runtime_view_for_state(
        &self,
        state: &AgentState,
        identity: &AgentIdentityView,
    ) -> Result<SkillsRuntimeView> {
        let skill_roots = effective_skill_root_registrations(
            self.skill_visibility(identity),
            self.user_home().as_deref(),
            &state.id,
            self.agent_home().as_path(),
            state
                .active_workspace_entry
                .as_ref()
                .map(|entry| entry.execution_root.as_path()),
        );
        let mut view = if let Some(bridge) = self.inner.host_bridge.as_ref() {
            let registry = bridge.skills_registry()?;
            let mut registry = registry.write().await;
            registry.sync_effective_roots(skill_roots.clone())?;
            skills_runtime_view_from_catalog(
                registry.effective_catalog_for_roots(&skill_roots),
                &skill_roots,
                &state.active_skills,
            )?
        } else {
            let mut registry = crate::skills::SkillsRegistry::new();
            registry.replace_roots(skill_roots.clone())?;
            skills_runtime_view_from_catalog(
                registry.effective_catalog_for_roots(&skill_roots),
                &skill_roots,
                &state.active_skills,
            )?
        };
        view.agent_templates_catalog = discover_agent_templates_catalog(
            self.user_home().as_deref(),
            self.agent_home().as_path(),
        );
        Ok(view)
    }

    pub(crate) async fn sync_effective_skill_roots_for_state(
        &self,
        _state: &AgentState,
    ) -> Result<()> {
        // Source ACK does not wait for resource I/O or hold its owner for it.
        self.inner
            .resources
            .registry
            .invalidate(resource_observation::ResourceInvalidation::WorkspaceChange)?;
        self.inner.resources.notify();
        Ok(())
    }

    #[inline(never)]
    fn begin_interactive_turn_with_provenance<'a>(
        &'a self,
        message: Option<&'a MessageEnvelope>,
        operator_binding_id: Option<&'a str>,
        operator_reply_route_id: Option<&'a str>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<(String, u64)>> + Send + 'a>>
    {
        // The prepared input and private candidate stay on this heap frame,
        // rather than enlarging every dispatch/recovery caller's stack frame.
        Box::pin(self.begin_interactive_turn_with_provenance_inner(
            message,
            operator_binding_id,
            operator_reply_route_id,
            execution_admission_provenance,
            None,
        ))
    }

    #[inline(never)]
    fn begin_dispatch_turn<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        operator_binding_id: Option<&'a str>,
        operator_reply_route_id: Option<&'a str>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        prior_closure: &'a ClosureDecision,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<(String, u64)>> + Send + 'a>>
    {
        Box::pin(self.begin_interactive_turn_with_provenance_inner(
            Some(message),
            operator_binding_id,
            operator_reply_route_id,
            execution_admission_provenance,
            Some(prior_closure),
        ))
    }

    async fn begin_interactive_turn_with_provenance_inner(
        &self,
        message: Option<&MessageEnvelope>,
        operator_binding_id: Option<&str>,
        operator_reply_route_id: Option<&str>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        dispatch_prior_closure: Option<&ClosureDecision>,
    ) -> Result<(String, u64)> {
        use self::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key,
        };
        let mut guard = self.begin_mutation().await?;
        let mut roots = std::collections::BTreeSet::new();
        let mut replay_turn_selected = false;
        if let Some(message) = message {
            anyhow::ensure!(
                message.agent_id == guard.state.id,
                "turn input agent mismatch"
            );
            roots.insert(Key::new(Family::Message, &message.id));
        }
        if let Some(binding) = &guard.state.current_execution_binding {
            roots.insert(Key::new(Family::Message, &binding.source_message_id));
            roots.insert(Key::new(Family::Turn, &binding.turn_id));
            if let Some(attempt_id) = &binding.activation_id {
                roots.insert(Key::new(Family::Attempt, attempt_id));
            }
            if let Some(work_item_id) = &binding.work_item_id {
                roots.insert(Key::new(Family::WorkExecution, work_item_id));
            }
        }
        if let Some(ExecutionAdmissionProvenance::Canonical { activation_id, .. }) =
            execution_admission_provenance.as_ref()
        {
            roots.insert(Key::new(Family::Attempt, activation_id));
            if let Some(source_turn_id) =
                message.and_then(|message| message.source_refs.get("replay_source_turn_id"))
            {
                // A claim may reserve this ID before the body exists. Presence
                // only selects a root; preparation still checks its qualification.
                let scope = guard.input_evidence_scope();
                replay_turn_selected = self.inner.runtime_db.read_for_preparation_labelled(
                    "turn.begin_interactive_optional_replay_turn",
                    |tx| {
                        crate::runtime_db::input_evidence_snapshot::optional_turn_present_tx(
                            tx,
                            &scope,
                            source_turn_id,
                        )
                    },
                )?;
                if replay_turn_selected {
                    roots.insert(Key::new(Family::Turn, source_turn_id));
                }
            }
        }
        guard.prepare_narrow_observer_inputs(roots.clone()).await?;
        let inputs = guard.capture_scoped_input_roots_read(
            "turn.begin_interactive_inputs",
            roots,
            Default::default(),
            true,
            None,
            None,
        )?;
        let execution = inputs.execution_state_if_initialized()?;
        // A payload Turn ID is a preallocation/replay hint. Only this captured
        // canonical assignment grants the previous Turn's body and terminal.
        let assigned_source_turn = if let Some(message) = message {
            let assignment = inputs.message_turn_keys.get(&message.id).ok_or_else(|| {
                self::resident_input_evidence::InputEvidenceReadError::NeedsPreparation(Key::new(
                    Family::Message,
                    &message.id,
                ))
            })?;
            assignment
                .as_deref()
                .map(|turn_id| {
                    provider_recovery::captured_turn(&inputs, turn_id)?
                        .map(|turn| (turn_id.to_owned(), turn))
                        .ok_or_else(|| anyhow!("assigned turn input source is unavailable"))
                })
                .transpose()?
        } else {
            None
        };
        if dispatch_prior_closure.is_some() {
            if let Some(message) = message {
                if let Some(original) = self.retry_started_dispatch(
                    &guard,
                    message,
                    &inputs,
                    execution_admission_provenance.as_ref(),
                )? {
                    let mut request = resident_work::WorkCaptureRequest::current();
                    request.required_turn_ids.insert(original.0.clone());
                    request
                        .required_trigger_message_ids
                        .insert(message.id.clone());
                    guard.prepare_owner_work_request(&request).await?;
                    return Ok(original);
                }
            }
        }
        let original_claim = if assigned_source_turn
            .as_ref()
            .is_some_and(|(_, turn)| turn.terminal.is_none())
        {
            let source = message.context("assigned Turn has no actual source")?;
            anyhow::ensure!(
                dispatch_prior_closure.is_some(),
                started_dispatch::StartedDispatchConflict(
                    "historical assignment reentry requires an actual dispatch"
                )
            );
            Some(self.original_dispatch_claim(
                &guard,
                source,
                &inputs,
                execution_admission_provenance.as_ref(),
            )?)
        } else {
            None
        };
        let canonical_batch_source = match message.filter(|_| replay_turn_selected) {
            Some(message) => Self::canonical_idle_batch_replay_source(
                &inputs,
                execution.as_ref(),
                message,
                execution_admission_provenance.as_ref(),
            )?,
            None => None,
        };
        let replay_source = canonical_batch_source
            .map(|(id, turn)| (id, Some(turn)))
            .or_else(|| {
                message
                    .and_then(|message| message.source_refs.get("replay_source_turn_id"))
                    .map(|source_turn_id| {
                        if let Some((assigned_id, source)) = &assigned_source_turn {
                            (assigned_id.clone(), Some(source.clone()))
                        } else {
                            // Claim-only reentry grants no historical body.
                            (source_turn_id.clone(), None)
                        }
                    })
            });
        let terminal_source_turn = replay_source
            .is_none()
            .then_some(assigned_source_turn.as_ref())
            .flatten()
            .filter(|(_, turn)| turn.terminal.is_some())
            .cloned();
        #[allow(deprecated)]
        let canonical_execution_binding = match execution_admission_provenance.as_ref() {
            Some(ExecutionAdmissionProvenance::Canonical { activation_id, .. }) => {
                let message = message.ok_or_else(|| {
                    anyhow!("canonical execution admission requires a source message")
                })?;
                let attempt = execution
                    .as_ref()
                    .and_then(|state| state.attempts.get(activation_id).cloned())
                    .ok_or_else(|| {
                        anyhow!("canonical execution admission references an unknown attempt")
                    })?;
                anyhow::ensure!(
                    attempt.agent_id == message.agent_id
                        && attempt.source_message_id.as_deref() == Some(message.id.as_str()),
                    "canonical turn admission source differs from the original claim"
                );
                let owner = attempt.turn_owner();
                Some((attempt, owner))
            }
            Some(ExecutionAdmissionProvenance::LegacyCompat { .. }) => {
                return Err(anyhow!(
                    "legacy-compatible execution admission is historical read-only state"
                ));
            }
            None => None,
        };
        if let Some(message) = message {
            let work_item_id = message.work_item_id.clone().or_else(|| {
                guard
                    .state
                    .current_turn_work_item_id
                    .clone()
                    .or_else(|| guard.state.current_work_item_id.clone())
            });
            let activation_id = scheduler_executor::canonical_activation_id(&message.id);
            let scenario = match message.delivery_surface {
                Some(MessageDeliverySurface::TaskRejoin) => {
                    Some(scheduler::EXACT_TASK_REJOIN_SCENARIO)
                }
                Some(MessageDeliverySurface::RuntimeSystem) => {
                    Some(scheduler::WORK_ITEM_AUTONOMOUS_CONTINUATION_SCENARIO)
                }
                _ => None,
            };
            let authoritative_without_activation = work_item_id.is_some()
                && message.authority_class == AuthorityClass::RuntimeInstruction
                && scenario.is_some()
                && execution
                    .as_ref()
                    .is_none_or(|state| !state.attempts.contains_key(&activation_id));
            if authoritative_without_activation {
                guard
                    .append_original_audit_event(AuditEvent::legacy(
                        "authoritative_work_item_turn_without_activation",
                        serde_json::json!({
                            "agent_id": message.agent_id,
                            "message_id": message.id,
                            "work_item_id": work_item_id,
                            "scenario_class": scenario.map(|scenario| scenario.as_str()),
                            "delivery_surface": message.delivery_surface,
                        }),
                    ))
                    .await?;
            }
        }
        let projected_turn_work_item_id = if let Some((_, owner)) = &canonical_execution_binding {
            owner.work_item_id().map(ToString::to_string)
        } else if let Some((_, source_turn)) = &replay_source {
            source_turn
                .as_ref()
                .and_then(|turn| turn.current_work_item_id.clone())
        } else {
            guard
                .state
                .current_turn_work_item_id
                .clone()
                .or_else(|| guard.state.current_work_item_id.clone())
        };
        let binding_work_item_id = message.and_then(|message| {
            if canonical_execution_binding.is_some() {
                projected_turn_work_item_id.clone()
            } else {
                message
                    .work_item_id
                    .clone()
                    .or_else(|| projected_turn_work_item_id.clone())
            }
        });
        let fallback_work_revision = if canonical_execution_binding
            .as_ref()
            .and_then(|(attempt, _)| attempt.admitted_fences.work_item_source_revision)
            .is_none()
        {
            if let Some(work_item_id) = &binding_work_item_id {
                let key =
                    resident_work::WorkKey::new(resident_work::WorkFamily::Work, work_item_id);
                let mut request = resident_work::WorkCaptureRequest::current();
                request.include_live = false;
                request.nonopen_limit = 0;
                request.mandatory_roots.insert(key.clone());
                guard.prepare_owner_work_request(&request).await?;
                let work = guard.capture_work(&request)?;
                match work.lookup(&key)? {
                    Some(record) => match &record.record {
                        resident_work::CanonicalWorkRecord::Work(item) => Some(item.revision),
                        _ => anyhow::bail!("StartedTurn Work revision has a different family"),
                    },
                    None => None,
                }
            } else {
                None
            }
        } else {
            None
        };
        if canonical_execution_binding.is_none() {
            if let Some(work_item_id) = &binding_work_item_id {
                // Earlier Audit ACKs trim roots to the old posture; ensure the
                // narrow observer slice keeps the active WorkExecution root.
                guard
                    .prepare_narrow_observer_inputs(std::collections::BTreeSet::from([Key::new(
                        Family::WorkExecution,
                        work_item_id,
                    )]))
                    .await?;
            }
        }
        // A payload hint reserves no historical Turn. Observe only occupancy;
        // loading its body here would turn an unrelated hint into replay proof.
        let hinted_turn_occupied = if assigned_source_turn.is_none()
            && replay_source.is_none()
            && terminal_source_turn.is_none()
        {
            match message.and_then(|message| normalized_turn_id(message.turn_id.as_deref())) {
                Some(id) => {
                    let scope = guard.input_evidence_scope();
                    self.inner.runtime_db.read_for_preparation_labelled(
                        "turn.begin_interactive_hint_turn_present",
                        |tx| {
                            crate::runtime_db::input_evidence_snapshot::optional_turn_present_tx(
                                tx, &scope, &id,
                            )
                        },
                    )?
                }
                None => false,
            }
        } else {
            false
        };
        let state = {
            guard.state.turn_index = self
                .inner
                .runtime_db
                .turn_records()
                .prepare_next_index(&guard.input_evidence_scope(), guard.state.turn_index)?;
            let turn_id = if assigned_source_turn.is_some()
                || replay_source.is_some()
                || terminal_source_turn.is_some()
                || hinted_turn_occupied
            {
                crate::ids::turn_id()
            } else {
                message
                    .and_then(|message| normalized_turn_id(message.turn_id.as_deref()))
                    .unwrap_or_else(crate::ids::turn_id)
            };
            let state = &mut guard.state;
            state.current_turn_id = Some(turn_id.clone());
            state.last_turn_terminal = None;
            if let Some((_, owner)) = canonical_execution_binding.as_ref() {
                state.current_turn_work_item_id = owner.work_item_id().map(ToString::to_string);
            } else if let Some((_, source_turn)) = replay_source.as_ref() {
                state.current_turn_work_item_id = source_turn
                    .as_ref()
                    .and_then(|turn| turn.current_work_item_id.clone());
            } else if state.current_turn_work_item_id.is_none() {
                state.current_turn_work_item_id = state.current_work_item_id.clone();
            }
            state.current_execution_binding = message.map(|message| {
                let work_item_id = if canonical_execution_binding.is_some() {
                    canonical_execution_binding
                        .as_ref()
                        .and_then(|(_, owner)| owner.work_item_id().map(ToString::to_string))
                } else {
                    message
                        .work_item_id
                        .clone()
                        .or_else(|| state.current_turn_work_item_id.clone())
                };
                let claimed_work_revision = canonical_execution_binding
                    .as_ref()
                    .and_then(|(attempt, _)| attempt.admitted_fences.work_item_source_revision)
                    .or(fallback_work_revision);
                let activation_id = canonical_execution_binding
                    .as_ref()
                    .map(|(attempt, _)| attempt.attempt_id.clone());
                WorkItemExecutionBinding {
                    activation_id,
                    admission_provenance: execution_admission_provenance.clone(),
                    source_message_id: message.id.clone(),
                    turn_id,
                    owner: canonical_execution_binding
                        .as_ref()
                        .map(|(_, owner)| owner.clone()),
                    work_item_id,
                    claimed_work_revision,
                }
            });
            state.current_turn_operator_binding_id = operator_binding_id.and_then(|binding_id| {
                let binding_id = binding_id.trim();
                if binding_id.is_empty() {
                    None
                } else {
                    Some(binding_id.to_string())
                }
            });
            state.current_turn_operator_reply_route_id =
                operator_reply_route_id.and_then(|route| {
                    let route = route.trim();
                    if route.is_empty() {
                        None
                    } else {
                        Some(route.to_string())
                    }
                });
            state.active_skills.retain(|skill| {
                matches!(skill.activation_state, SkillActivationState::SessionActive)
            });
            let prior_terminal = terminal_source_turn
                .as_ref()
                .map(|(_, turn)| turn)
                .or_else(|| replay_source.as_ref().and_then(|(_, turn)| turn.as_ref()))
                .and_then(|turn| turn.terminal.clone());
            let mut started_turn = Self::build_started_turn_record(
                &guard.state,
                message,
                prior_terminal.clone(),
                self.now(),
            )?;
            if let Some((attempt, _)) = &canonical_execution_binding {
                started_turn.attribution = attempt.binding.turn_attribution();
            }
            started_turn.operator_dispatch_fenced = dispatch_prior_closure.is_some()
                && message.is_some_and(|source| source.kind == MessageKind::OperatorPrompt)
                && canonical_execution_binding.is_some();
            if let (Some(message), Some((source_id, _))) = (
                message,
                replay_source
                    .as_ref()
                    .map(|(id, turn)| (id, turn.as_ref()))
                    .or_else(|| {
                        terminal_source_turn
                            .as_ref()
                            .map(|(id, turn)| (id, Some(turn)))
                    }),
            ) {
                started_turn.replay = Some(crate::types::TurnReplayProvenance {
                    source_message_id: message.id.clone(),
                    source_turn_id: source_id.clone(),
                    reason: "interrupted_queue_claim_reentry".into(),
                    prior_terminal,
                });
            }
            // The posture, actual input assignment and started Turn publish as
            // one acknowledged candidate, so no reader sees a dangling binding.
            if let Some(prior_closure) = dispatch_prior_closure {
                use crate::runtime_db::{
                    dispatch_memory::DispatchMemoryStart,
                    episode_memory::{EpisodeMemoryInvocation, EpisodeMemoryKey},
                };
                let source = message.context("dispatch memory requires its actual source")?;
                let start = DispatchMemoryStart::new(
                    EpisodeMemoryKey {
                        agent_id: guard.state.id.clone(),
                        identity_incarnation: self.inner.identity_incarnation,
                        actual_dispatch_turn_id: started_turn.turn_id.clone(),
                    },
                    EpisodeMemoryInvocation {
                        message_id: source.id.clone(),
                        turn_index: started_turn.turn_index,
                    },
                    source,
                    prior_closure.clone(),
                    guard.committed_state().working_memory.clone(),
                )?;
                guard
                    .persist_started_dispatch(started_turn, start, original_claim)
                    .await?;
            } else {
                guard.persist_state_with_started_turn(started_turn).await?;
            }
            guard.state.clone()
        };
        {
            // StartedTurn initializes its complete Turn/trigger Wait relations,
            // including standalone execution and reducer-only dispatches.
            let mut request = resident_work::WorkCaptureRequest::current();
            request.required_turn_ids.insert(
                state
                    .current_turn_id
                    .clone()
                    .context("started dispatch Turn missing")?,
            );
            if let Some(message) = message {
                request
                    .required_trigger_message_ids
                    .insert(message.id.clone());
            }
            guard.prepare_owner_work_request(&request).await?;
        }
        drop(guard);
        self.append_state_changed_events(&state).await?;
        if let Some(message) = message {
            self.append_original_audit_event(AuditEvent::legacy(
                "turn_started",
                serde_json::json!({
                    "agent_id": message.agent_id.clone(),
                    "message_id": message.id.clone(),
                    "turn_id": state.current_turn_id.clone(),
                    "message_kind": message.kind.clone(),
                    "run_id": state.current_run_id,
                    "turn_index": state.turn_index,
                }),
            ))
            .await?;
            if let Some((source_turn_id, source_turn)) = replay_source {
                self.append_original_audit_event(AuditEvent::legacy(
                    "turn_replay_started",
                    serde_json::json!({
                        "agent_id": message.agent_id,
                        "message_id": message.id,
                        "source_turn_id": source_turn_id,
                        "replay_turn_id": state.current_turn_id,
                        "reason": "interrupted_queue_claim_reentry",
                        "source_work_item_id": source_turn
                            .as_ref()
                            .and_then(|turn| turn.current_work_item_id.clone()),
                        "prior_terminal": source_turn.and_then(|turn| turn.terminal),
                    }),
                ))
                .await?;
            }
        }
        Ok((
            state.current_turn_id.expect("started turn identity"),
            state.turn_index,
        ))
    }

    #[cfg(test)]
    async fn begin_interactive_turn(
        &self,
        message: Option<&MessageEnvelope>,
        operator_binding_id: Option<&str>,
        operator_reply_route_id: Option<&str>,
    ) -> Result<()> {
        let provenance = if let Some(message) = message {
            let activation_id = scheduler_executor::canonical_activation_id(&message.id);
            let execution = self
                .inner
                .runtime_db
                .transitions()
                .load_execution_protocol_state_if_initialized(&message.agent_id)?;
            if execution
                .as_ref()
                .is_some_and(|state| state.attempts.contains_key(&activation_id))
            {
                let scenario_class =
                    scheduler::canonical_activation_candidate(message, None, None)?
                        .map(|candidate| candidate.scenario_class())
                        .unwrap_or(scheduler::EXACT_WAIT_RESUME_SCENARIO);
                Some(ExecutionAdmissionProvenance::Canonical {
                    scenario_class,
                    activation_id,
                })
            } else {
                None
            }
        } else {
            None
        };
        self.begin_interactive_turn_with_provenance(
            message,
            operator_binding_id,
            operator_reply_route_id,
            provenance,
        )
        .await
        .map(|_| ())
    }

    fn operator_transport_from_message(
        message: &MessageEnvelope,
    ) -> (Option<String>, Option<String>) {
        let transport = message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("operator_transport"))
            .cloned();
        let binding_id = transport
            .as_ref()
            .and_then(|metadata| metadata.get("binding_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|binding_id| !binding_id.is_empty())
            .map(ToString::to_string);
        let reply_route_id = transport
            .as_ref()
            .and_then(|metadata| metadata.get("reply_route_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|route| !route.is_empty())
            .map(ToString::to_string);
        (binding_id, reply_route_id)
    }

    pub(crate) async fn promote_turn_active_skills(&self) -> Result<()> {
        let mut guard = self.begin_mutation().await?;
        for skill in &mut guard.state.active_skills {
            if matches!(skill.activation_state, SkillActivationState::TurnActive) {
                skill.activation_state = SkillActivationState::SessionActive;
            }
        }
        guard.persist_state(&self.inner.storage).await?;
        Ok(())
    }

    pub(crate) async fn record_skill_tool_activation(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        result: &ToolResult,
    ) -> Result<()> {
        match tool_name {
            "Read" | "ReadFile" => {
                if let Some(file_path) = input.get("file_path").and_then(|value| value.as_str()) {
                    self.record_skill_read_activation(file_path, SkillLoadReason::ReadSkillMd)
                        .await?;
                }
            }
            crate::tool::names::EXEC_COMMAND => {
                if let Some(command) = input.get("cmd").and_then(|value| value.as_str()) {
                    self.record_skill_command_activation(command).await?;
                }
            }
            crate::tool::names::EXEC_COMMAND_BATCH => {
                if let Some(batch) = result
                    .envelope
                    .result
                    .as_ref()
                    .and_then(decode_exec_command_batch_result)
                {
                    for item in batch.items {
                        if matches!(item.status, ExecCommandBatchItemStatus::Completed) {
                            self.record_skill_command_activation(&item.cmd).await?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) async fn record_skill_read_activation(
        &self,
        file_path: &str,
        load_reason: SkillLoadReason,
    ) -> Result<()> {
        let execution = self
            .effective_execution(ExecutionScopeKind::AgentTurn)
            .await?;
        let resolved_path = execution.workspace.resolve_read_path(file_path)?;
        let state_snapshot = {
            let guard = self.inner.agent.lock().await;
            guard.state.clone()
        };
        let identity = self.agent_identity_view().await?;
        let skills = self
            .skills_runtime_view_for_state(&state_snapshot, &identity)
            .await?;
        let Some(skill) = skill_for_activation_path(&skills.discoverable_skills, &resolved_path)
        else {
            return Ok(());
        };
        let mut guard = self.begin_mutation().await?;
        let turn_index = guard.state.turn_index;
        let agent_id = guard.state.id.clone();
        let run_id = guard.state.current_run_id.clone();

        let repeated = if let Some(existing) = guard
            .state
            .active_skills
            .iter_mut()
            .find(|record| record.skill_id == skill.skill_id)
        {
            existing.activation_state = SkillActivationState::TurnActive;
            existing.activation_source = SkillActivationSource::ImplicitFromCatalog;
            existing.activated_at_turn = turn_index;
            true
        } else {
            guard
                .state
                .active_skills
                .push(crate::types::ActiveSkillRecord {
                    skill_id: skill.skill_id.clone(),
                    name: skill.name.clone(),
                    path: skill.path.clone(),
                    scope: skill.scope.clone(),
                    agent_id: agent_id.clone(),
                    activation_source: SkillActivationSource::ImplicitFromCatalog,
                    activation_state: SkillActivationState::TurnActive,
                    activated_at_turn: turn_index,
                });
            false
        };
        guard.persist_state(&self.inner.storage).await?;
        guard
            .append_original_audit_event(AuditEvent::legacy(
                "skill_activated",
                serde_json::json!({
                    "agent_id": agent_id,
                    "skill_id": skill.skill_id,
                    "skill_name": skill.name,
                    "path": resolved_path,
                    "entrypoint_path": skill.path,
                    "scope": skill.scope,
                    "activation_source": SkillActivationSource::ImplicitFromCatalog,
                    "activation_state": SkillActivationState::TurnActive,
                    "load_reason": load_reason,
                    "turn_index": turn_index,
                    "run_id": run_id,
                    "repeated": repeated,
                }),
            ))
            .await?;
        Ok(())
    }

    async fn record_skill_command_activation(&self, command: &str) -> Result<()> {
        let execution = self
            .effective_execution(ExecutionScopeKind::AgentTurn)
            .await?;
        let state_snapshot = {
            let guard = self.inner.agent.lock().await;
            guard.state.clone()
        };
        let identity = self.agent_identity_view().await?;
        let skills = self
            .skills_runtime_view_for_state(&state_snapshot, &identity)
            .await?;

        for skill in skills.discoverable_skills.iter() {
            if let Some((activation_path, load_reason)) =
                command_skill_activation(command, &skill, execution.workspace.workspace_anchor())
            {
                let activation_path = activation_path.to_string_lossy().into_owned();
                self.record_skill_read_activation(&activation_path, load_reason)
                    .await?;
            }
        }
        Ok(())
    }

    async fn enqueue_idle_tick_with_replies(
        &self,
        message: MessageEnvelope,
        waiting: &scheduler_executor::WaitingReplyQueue,
    ) -> Result<bool> {
        let (_, _, applied) =
            Box::pin(self.enqueue_internal(message, None, None, None, Some(waiting))).await?;
        Ok(applied)
    }

    pub async fn enqueue(&self, message: MessageEnvelope) -> Result<MessageEnvelope> {
        // Keep admission state out of nested provider/dispatch futures.
        let (message, _, _) =
            Box::pin(self.enqueue_internal(message, None, None, None, None)).await?;
        Ok(message)
    }

    pub(crate) async fn enqueue_supervised_invocation(
        &self,
        message: MessageEnvelope,
        parent_task: &TaskRecord,
        child_incarnation: u64,
    ) -> Result<MessageEnvelope> {
        // Preserve the same admission heap boundary as ordinary enqueue:
        // supervised admission also runs beneath provider/tool dispatch.
        let (message, _, _) = Box::pin(self.enqueue_internal(
            message,
            None,
            Some((parent_task, child_incarnation)),
            None,
            None,
        ))
        .await?;
        Ok(message)
    }

    pub(crate) async fn enqueue_delivery(
        &self,
        message: MessageEnvelope,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<AgentMessageDeliveryReceipt> {
        let (_, receipt, _) =
            Box::pin(self.enqueue_internal(message, Some(delivery), None, None, None)).await?;
        receipt.context("delivery admission completed without a receipt")
    }

    #[cfg(test)]
    pub(crate) async fn enqueue_supervised_invocation_with_fault_for_test(
        &self,
        message: MessageEnvelope,
        parent_task: &TaskRecord,
        child_incarnation: u64,
        fault: TransitionFaultPoint,
    ) -> Result<MessageEnvelope> {
        self.enqueue_internal(
            message,
            None,
            Some((parent_task, child_incarnation)),
            Some(fault),
            None,
        )
        .await
        .map(|value| value.0)
    }

    async fn enqueue_internal(
        &self,
        mut message: MessageEnvelope,
        delivery: Option<&AgentMessageDeliveryRecord>,
        supervised_invocation: Option<(&TaskRecord, u64)>,
        mut original_fault: Option<TransitionFaultPoint>,
        idle_replies: Option<&scheduler_executor::WaitingReplyQueue>,
    ) -> Result<(MessageEnvelope, Option<AgentMessageDeliveryReceipt>, bool)> {
        let _admission = self.execution_admission_lease()?;
        if supervised_invocation.is_some() {
            if let Some(existing) = self.inner.storage.read_message_by_id(&message.id)? {
                if message.turn_id.is_none() {
                    message.turn_id = existing.turn_id;
                }
                if message.trace_context.is_none() {
                    message.trace_context = existing.trace_context;
                }
            }
        }
        message.normalize_admission_fields();
        message.turn_id = normalized_turn_id(message.turn_id.as_deref());
        if message.turn_id.is_none() {
            message.turn_id = Some(crate::ids::turn_id());
        }
        if message.trace_context.is_none() {
            message.trace_context = Some(crate::observability::TraceContext::new_root(true));
        }
        let enqueue_started_at = chrono::Utc::now();
        for attempt in 0..ENQUEUE_AGENT_STATE_MAX_ATTEMPTS {
            match Box::pin(self.enqueue_attempt(
                &message,
                delivery,
                supervised_invocation,
                original_fault.take(),
                idle_replies,
            ))
            .await
            {
                Ok(mut commit) => {
                    commit.effects.notify_scheduler =
                        commit.delivery_receipt.as_ref().is_none_or(|receipt| {
                            receipt.outcome == AgentMessageDeliveryOutcome::Accepted
                                && !receipt.idempotent_replay
                        });
                    let receipt = commit.delivery_receipt.clone();
                    let applied = commit.applied;
                    self.apply_transition_commit(commit).await;
                    if let Some(parent) = message.trace_context.as_ref() {
                        let span_context = parent.child();
                        crate::observability::record_span(
                            &span_context,
                            crate::observability::completed_span(
                                "holon.message.enqueue",
                                &span_context,
                                Some(parent.span_id.clone()),
                                enqueue_started_at,
                                crate::observability::TraceSpanStatus::Ok,
                                crate::observability::TraceAttributes {
                                    agent_id: Some(message.agent_id.clone()),
                                    message_id: Some(message.id.clone()),
                                    turn_id: message.turn_id.clone(),
                                    work_item_id: message.work_item_id.clone(),
                                    task_id: message.task_id.clone(),
                                    ..Default::default()
                                },
                            ),
                        );
                    }
                    return Ok((message, receipt, applied));
                }
                Err(error) => {
                    let can_retry = attempt + 1 < ENQUEUE_AGENT_STATE_MAX_ATTEMPTS
                        && retryable_enqueue_conflict(&error, message.agent_id.as_str());
                    if !can_retry {
                        if retryable_enqueue_conflict(&error, message.agent_id.as_str()) {
                            tracing::warn!(
                                error = %error,
                                retryable = true,
                                agent_id = %message.agent_id,
                                attempt = attempt + 1,
                                max_attempts = ENQUEUE_AGENT_STATE_MAX_ATTEMPTS,
                                "runtime message enqueue OCC retries exhausted"
                            );
                        }
                        return Err(error);
                    }
                    if !self
                        .refresh_enqueue_agent_state_baseline(&message.agent_id)
                        .await?
                    {
                        tracing::warn!(
                            error = %error,
                            retryable = true,
                            agent_id = %message.agent_id,
                            attempt = attempt + 1,
                            max_attempts = ENQUEUE_AGENT_STATE_MAX_ATTEMPTS,
                            "runtime message enqueue OCC baseline refresh failed"
                        );
                        return Err(error);
                    }
                }
            }
        }
        unreachable!("enqueue attempts always return or retry")
    }

    async fn enqueue_attempt(
        &self,
        message: &MessageEnvelope,
        delivery: Option<&AgentMessageDeliveryRecord>,
        supervised_invocation: Option<(&TaskRecord, u64)>,
        original_fault: Option<TransitionFaultPoint>,
        idle_replies: Option<&scheduler_executor::WaitingReplyQueue>,
    ) -> Result<TransitionCommit> {
        let existing_queue_entry = self.inner.runtime_db.queue_entries().latest(&message.id)?;
        if supervised_invocation.is_none()
            && existing_queue_entry.as_ref().is_some_and(|entry| {
                matches!(
                    entry.status,
                    QueueEntryStatus::Dequeued
                        | QueueEntryStatus::Interjected
                        | QueueEntryStatus::Processed
                        | QueueEntryStatus::Aborted
                        | QueueEntryStatus::Dropped
                        | QueueEntryStatus::Quarantined
                )
            })
        {
            return Ok(TransitionCommit::default());
        }
        let mut audit_events = vec![AuditEvent::legacy(
            "message_admitted",
            serde_json::json!({
                "message_id": message.id.clone(),
                "agent_id": message.agent_id.clone(),
                "kind": message.kind.clone(),
                "origin": message.origin.clone(),
                "authority_class": message.authority_class,
                "delivery_surface": message.delivery_surface,
                "admission_context": message.admission_context,
                "trigger_kind": message.trigger_kind,
                "work_item_id": message.work_item_id.clone(),
                "task_id": message.task_id.clone(),
                "source_refs": message.source_refs.clone(),
                "correlation_id": message.correlation_id.clone(),
                "causation_id": message.causation_id.clone(),
                "routing_context": message.routing_context.clone(),
            }),
        )];
        let commit = {
            let (mut guard, supervised_parent_scope, message_wait_scope) =
                if let Some((parent_task, child_incarnation)) = supervised_invocation {
                    let (guard, scope) = self
                        .begin_supervised_invocation_mutation(parent_task, child_incarnation)
                        .await?;
                    (guard, Some(scope), None)
                } else {
                    let (guard, scope) = self.begin_message_delivery_mutation(delivery).await?;
                    (guard, None, scope)
                };
            if let Some(waiting) = idle_replies {
                if let Some(admission) = waiting.inbox.as_deref() {
                    if !self.accepts_inbox_tick(&guard, waiting, admission)? {
                        return Ok(TransitionCommit::default());
                    }
                } else if !waiting.is_current(&guard)? || waiting.has_eligible_input(&guard) {
                    return Ok(TransitionCommit::default());
                }
            }
            anyhow::ensure!(
                !self.inner.shutdown_requested.load(Ordering::SeqCst),
                "runtime_execution_admission_closed"
            );
            if supervised_invocation.is_some() {
                anyhow::ensure!(
                    guard.state.id == message.agent_id,
                    "supervised_invocation_runtime_target_mismatch"
                );
            }
            if matches!(
                &message.origin,
                MessageOrigin::System { subsystem } if subsystem == "task_result_recovery"
            ) && message.authority_class == AuthorityClass::RuntimeInstruction
            {
                if let Some(owner_key) = message.source_refs.get("task_result_owner_key") {
                    if let Some(existing_id) =
                        task_result_recovery::prepare_outstanding_recovery_message_id(
                            self,
                            &mut guard,
                            message.work_item_id.as_deref(),
                            owner_key,
                        )
                        .await?
                    {
                        if existing_id.id() != message.id {
                            return Ok(TransitionCommit::default());
                        }
                    }
                }
            }
            let queue_needs_push = guard
                .queue
                .select(|queued| queued.id == message.id)
                .is_none();
            let expected_persisted_state = guard.committed_state().clone();
            let mut committed_state = guard.state.clone();
            if let Some(admission) = idle_replies.and_then(|waiting| waiting.inbox.as_deref()) {
                // Commit the fulfilled watermark, message and evidence together.
                committed_state
                    .inbox_wake
                    .as_mut()
                    .expect("checked above")
                    .settle();
                audit_events.push(AuditEvent::legacy(
                    "system_tick_emitted",
                    serde_json::json!({
                        "subsystem": "wake_hint",
                        "wake_hint": message.metadata.as_ref().and_then(|m| m.get("wake_hint")),
                        "inbox_batch": admission.batch,
                        "message_id": message.id,
                    }),
                ));
            }
            let discard_due_to_stop = committed_state.status == AgentStatus::Stopped;
            if matches!(&message.origin, MessageOrigin::System { subsystem } if subsystem == "subagent_reclamation")
            {
                anyhow::ensure!(
                    !discard_due_to_stop,
                    "subagent_reminder_deferred: parent_stopped"
                );
                anyhow::ensure!(
                    committed_state
                        .turn_budget
                        .as_ref()
                        .is_none_or(|budget| committed_state
                            .turn_index
                            .saturating_sub(budget.run_start_turn_index)
                            < budget.max_turns),
                    "subagent_reminder_deferred: parent_budget_exhausted"
                );
                anyhow::ensure!(
                    self.inner
                        .runtime_db
                        .subagent_reminder_is_current(&message, self.now())?,
                    "subagent_reminder_stale: candidate supervision or identity changed"
                );
            }
            let previous_status = committed_state.status.clone();
            let previous_sleeping_until = committed_state.sleeping_until;
            committed_state.pending = guard
                .queue
                .len()
                .saturating_add(usize::from(queue_needs_push && !discard_due_to_stop));
            committed_state.last_wake_reason = Some(format!("{:?}", message.kind));
            if !discard_due_to_stop
                && scheduler::apply_message_wake_projection(&mut committed_state)
            {
                audit_events.push(AuditEvent::legacy(
                    "scheduler_posture_decision",
                    serde_json::json!({
                        "boundary": "message_admission",
                        "reason": "message_admission_wake",
                        "previous_status": previous_status,
                        "next_status": committed_state.status,
                        "evidence": [
                            format!("message_id={}", message.id),
                            format!("message_kind={:?}", message.kind),
                            format!("previous_sleeping_until={previous_sleeping_until:?}"),
                        ],
                    }),
                ));
            }
            let queue_status = if discard_due_to_stop {
                audit_events.push(AuditEvent::legacy(
                    "message_discarded_agent_stopped",
                    serde_json::json!({
                        "message_id": message.id,
                        "agent_id": message.agent_id,
                        "message_kind": message.kind,
                        "origin": message.origin,
                    }),
                ));
                QueueEntryStatus::Aborted
            } else {
                audit_events.push(AuditEvent::typed(
                    RuntimeEventKind::MessageEnqueued,
                    &MessageLifecycleAuditEvent::from_message(&message),
                )?);
                QueueEntryStatus::Queued
            };
            let command = crate::runtime_db::transitions::QueueTransitionCommand {
                agent_id: message.agent_id.clone(),
                operation: if discard_due_to_stop {
                    crate::runtime_db::transitions::QueueOperation::Discard
                } else {
                    crate::runtime_db::transitions::QueueOperation::Admit
                },
                mutation: crate::runtime_db::transitions::QueueMutation::Upsert(QueueEntryRecord {
                    message_id: message.id.clone(),
                    agent_id: message.agent_id.clone(),
                    priority: message.priority.clone(),
                    status: queue_status.clone(),
                    created_at: existing_queue_entry
                        .as_ref()
                        .map_or(message.created_at, |entry| entry.created_at),
                    updated_at: self.now(),
                }),
                scheduler_claim_work_item: None,
                agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                    expected: Some(Box::new(expected_persisted_state)),
                    record: Box::new(committed_state.clone()),
                }),
                message_evidence: vec![message.clone()],
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events,
                notify_scheduler: queue_status == QueueEntryStatus::Queued,
                fault: original_fault.or_else(|| self.take_transition_fault()),
                brief_evidence: Vec::new(),
            };
            let mut prepared =
                crate::runtime_db::transitions::PreparedQueueTransition::new(command);
            prepared.delivery = delivery.cloned();
            prepared.message_wait_scope = message_wait_scope;
            if let Some((parent_task, child_incarnation)) = supervised_invocation {
                prepared.supervised_invocation = Some(
                    crate::runtime_db::transitions::PreparedSupervisedInvocationAdmission {
                        parent_scope: supervised_parent_scope
                            .context("supervised invocation has no original parent reservation")?,
                        parent_task: parent_task.clone(),
                        child_incarnation,
                    },
                );
            }
            guard
                .commit_prepared_queue(crate::ids::audit_event_id(), prepared)
                .await?
        };
        Ok(commit)
    }

    pub(crate) async fn refresh_enqueue_agent_state_baseline(
        &self,
        agent_id: &str,
    ) -> Result<bool> {
        let mut guard = self.begin_mutation().await?;
        {
            // Candidate State comes from publication, so inspect the cache under
            // the reservation before accepting a different durable baseline.
            let cache = self.inner.agent.lock().await;
            if &cache.state != guard.committed_state() {
                return Ok(false);
            }
        }
        let Some(latest_persisted_state) = self
            .inner
            .runtime_db
            .agent_states()
            .latest_for_incarnation(agent_id, self.inner.identity_incarnation)?
        else {
            return Ok(false);
        };
        if latest_persisted_state.id != agent_id
            || guard.state.id != agent_id
            || &guard.state != guard.committed_state()
            || latest_persisted_state.pending != guard.queue.len()
        {
            return Ok(false);
        }
        guard
            .install_durable_readback(latest_persisted_state)
            .await?;
        Ok(true)
    }

    pub async fn append_audit_event(&self, kind: &str, data: serde_json::Value) -> Result<()> {
        self.append_original_audit_event(AuditEvent::legacy(kind, data))
            .await
    }

    /// Integration fixture entrypoint; uses the original Audit transaction and ACK.
    #[doc(hidden)]
    pub async fn append_audit_event_for_fixture(&self, event: AuditEvent) -> Result<()> {
        self.append_original_audit_event(event).await
    }

    #[inline(never)]
    pub(crate) fn append_original_audit_event(
        &self,
        event: AuditEvent,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + '_>> {
        // Keep each Audit await site small in the nested provider/tool loop.
        Box::pin(async move {
            self.inner.storage.event_log().ensure_writable()?;
            let mut mutation = self.begin_mutation().await?;
            mutation.append_original_audit_event(event).await
        })
    }

    /// Append an observation-only Audit event. It never consumes a pending
    /// transition-fault fixture, so fixtures keep targeting the next state
    /// transition instead of an observation write.
    pub(crate) fn append_observation_audit_event(
        &self,
        event: AuditEvent,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            self.inner.storage.event_log().ensure_writable()?;
            let mut mutation = self.begin_mutation().await?;
            mutation.append_observation_audit_event(event).await
        })
    }

    pub(crate) async fn append_decision_advisory_event(
        &self,
        event: &crate::decision_telemetry::DecisionAdvisoryCompletedEvent,
    ) -> Result<()> {
        self.append_original_audit_event(AuditEvent::typed(
            crate::runtime_event::RuntimeEventKind::DecisionAdvisoryCompleted,
            event,
        )?)
        .await
    }

    pub(crate) async fn append_decision_outcome_event(
        &self,
        event: &crate::decision_telemetry::DecisionOutcomeRecordedEvent,
    ) -> Result<()> {
        self.append_original_audit_event(AuditEvent::typed(
            crate::runtime_event::RuntimeEventKind::DecisionOutcomeRecorded,
            event,
        )?)
        .await
    }

    pub(crate) async fn record_decision_outcome_for_task(
        &self,
        task: &crate::types::TaskRecord,
    ) -> Result<()> {
        let Some(parent_message_id) = task.parent_message_id.as_deref() else {
            return Ok(());
        };
        let agent_id = self.inner.storage.current_agent_id()?;
        let events = self
            .inner
            .runtime_db
            .audit_events()
            // This bounded lookup intentionally correlates only recent
            // advisory/task events; older telemetry remains valid but may
            // lack an outcome association until an indexed lookup exists.
            .recent(agent_id.as_deref(), 512)?;
        let Some(advisory) = events.iter().rev().find(|event| {
            event.kind == "decision_advisory_completed"
                && event.data["message_id"].as_str() == Some(parent_message_id)
                && task.work_item_id.as_deref().is_none_or(|work_item_id| {
                    event.data["work_item_id"].as_str() == Some(work_item_id)
                })
        }) else {
            return Ok(());
        };
        let Some(decision_id) = advisory.data["decision_id"].as_str() else {
            return Ok(());
        };
        if events.iter().any(|event| {
            event.kind == "decision_outcome_recorded"
                && event.data["decision_id"].as_str() == Some(decision_id)
                && event.data["task_id"].as_str() == Some(task.id.as_str())
        }) {
            return Ok(());
        }
        let task_status = match task.status {
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Interrupted => "interrupted",
            TaskStatus::Cancelling => "cancelling",
            TaskStatus::Running => "running",
            TaskStatus::Queued => "queued",
        };
        let detail = task.detail.as_ref();
        let actual_choice = detail
            .and_then(|value| value.get("actual_choice").or_else(|| value.get("choice")))
            .and_then(|value| crate::decision_telemetry::safe_value(Some(value), 256));
        let operator_feedback = detail
            .and_then(|value| value.get("operator_feedback"))
            .and_then(|value| crate::decision_telemetry::safe_value(Some(value), 512));
        let baseline_choice = detail
            .and_then(|value| value.get("baseline_choice"))
            .and_then(|value| crate::decision_telemetry::safe_value(Some(value), 256));
        let result_label = detail
            .and_then(|value| value.get("result_label"))
            .and_then(|value| crate::decision_telemetry::safe_value(Some(value), 240))
            .or_else(|| {
                task.summary
                    .as_deref()
                    .map(|value| value.chars().take(240).collect::<String>())
            });
        let event = crate::decision_telemetry::DecisionOutcomeRecordedEvent {
            decision_id: decision_id.to_string(),
            agent_id: task.agent_id.clone(),
            turn_id: advisory.data["turn_id"].as_str().map(ToString::to_string),
            message_id: Some(parent_message_id.to_string()),
            work_item_id: task.work_item_id.clone(),
            task_id: task.id.clone(),
            task_status: task_status.to_string(),
            actual_choice,
            operator_feedback,
            result_label,
            error_class: matches!(task.status, TaskStatus::Failed)
                .then_some("task_failed".to_string()),
            baseline_choice,
            recorded_at: Utc::now(),
        };
        self.append_decision_outcome_event(&event).await
    }

    #[cfg(test)]
    pub(crate) async fn commit_queue_settlement(
        &self,
        record: QueueEntryRecord,
        audit_events: Vec<AuditEvent>,
        notify_scheduler: bool,
    ) -> Result<bool> {
        self.commit_queue_terminal_settlement(record, audit_events, notify_scheduler, None)
            .await
    }

    fn commit_queue_terminal_settlement<'a>(
        &'a self,
        record: QueueEntryRecord,
        audit_events: Vec<AuditEvent>,
        notify_scheduler: bool,
        terminal_transition: Option<&'a turn::TurnTerminalTransition>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<bool>> + Send + 'a>> {
        self.commit_queue_terminal_settlement_with_evidence(
            record,
            audit_events,
            notify_scheduler,
            terminal_transition,
            None,
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    async fn validate_terminal_brief_settlement(
        &self,
        transition: &turn::TurnTerminalTransition,
    ) -> Result<()> {
        let has_brief = !transition.turn_record.produced_brief_ids.is_empty();
        let no_brief_reason = transition.terminal.no_brief_reason.as_ref();
        let valid_no_brief = match (transition.terminal.kind, no_brief_reason) {
            (TurnTerminalKind::Completed, Some(TurnNoBriefReason::ReducerOnly { reason })) => {
                !reason.trim().is_empty()
            }
            (TurnTerminalKind::Completed, Some(TurnNoBriefReason::ToolOnlyWait)) => true,
            (TurnTerminalKind::Aborted, Some(TurnNoBriefReason::Aborted)) => true,
            (TurnTerminalKind::Interrupted, Some(TurnNoBriefReason::Interrupted)) => true,
            _ => false,
        };
        if (has_brief && no_brief_reason.is_none()) || (!has_brief && valid_no_brief) {
            return Ok(());
        }

        let diagnostic = serde_json::json!({
            "agent_id": transition.turn_record.agent_id,
            "turn_id": transition.terminal.turn_id,
            "turn_index": transition.terminal.turn_index,
            "terminal_kind": transition.terminal.kind,
            "produced_brief_ids": transition.turn_record.produced_brief_ids,
            "no_brief_reason": transition.terminal.no_brief_reason,
            "failure": if has_brief {
                "brief_and_no_brief_reason_are_mutually_exclusive"
            } else {
                "terminal_missing_brief_settlement"
            },
        });
        self.append_original_audit_event(AuditEvent::legacy(
            "turn_terminal_brief_settlement_failed",
            diagnostic,
        ))
        .await?;
        Err(anyhow!(
            "turn {} cannot settle: expected exactly one of canonical Brief or valid typed NoBrief reason",
            transition.terminal.turn_id
        ))
    }

    fn validate_wait_for_terminal_publication(
        &self,
        transition: &turn::TurnTerminalTransition,
        prepared: &PreparedWaitForSettlement,
        audit_events: &[AuditEvent],
    ) -> Result<()> {
        use crate::tool::tools::wait_for::WaitForDeliveryArg;

        match prepared.delivery {
            WaitForDeliveryArg::Silent => {
                let scope = prepared.brief_publication_scope.as_ref().ok_or_else(|| {
                    anyhow!("silent WaitFor settlement is missing its Brief publication scope")
                })?;
                anyhow::ensure!(
                    prepared.brief.is_none()
                        && transition.turn_record.produced_brief_ids == scope.existing_brief_ids
                        && transition.terminal.no_brief_reason
                            == if scope.existing_brief_ids.is_empty() {
                                Some(TurnNoBriefReason::ToolOnlyWait)
                            } else {
                                None
                            }
                        && audit_events
                            .iter()
                            .all(|event| event.kind != "brief_created"),
                    "silent WaitFor terminal settlement cannot publish a Brief"
                );
            }
            WaitForDeliveryArg::Final => {
                let brief = prepared.brief.as_ref().ok_or_else(|| {
                    anyhow!("final WaitFor settlement is missing its result Brief")
                })?;
                let scope = prepared.brief_publication_scope.as_ref().ok_or_else(|| {
                    anyhow!("final WaitFor settlement is missing its Brief publication scope")
                })?;
                let mut expected_brief_ids = scope.existing_brief_ids.clone();
                expected_brief_ids.push(brief.id.clone());
                anyhow::ensure!(
                    transition.turn_record.produced_brief_ids == expected_brief_ids,
                    "final WaitFor settlement must publish exactly its prepared Brief"
                );
                anyhow::ensure!(
                    brief.turn_id.as_deref() == Some(transition.terminal.turn_id.as_str())
                        && brief.turn_id.as_deref()
                            == Some(transition.turn_record.turn_id.as_str()),
                    "final WaitFor Brief must belong to the terminal Turn"
                );
                anyhow::ensure!(
                    brief.finalizes_assistant_round_id.is_some(),
                    "final WaitFor Brief must finalize its source assistant round"
                );
                let matching_created_events = audit_events
                    .iter()
                    .filter(|event| {
                        event.kind == "brief_created"
                            && event
                                .data
                                .get("brief_id")
                                .and_then(serde_json::Value::as_str)
                                == Some(brief.id.as_str())
                    })
                    .count();
                anyhow::ensure!(
                    matching_created_events == 1
                        && audit_events
                            .iter()
                            .filter(|event| event.kind == "brief_created")
                            .count()
                            == 1,
                    "final WaitFor settlement must contain exactly one matching brief_created event"
                );
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn commit_terminal_transition<'a>(
        &'a self,
        terminal_transition: &'a turn::TurnTerminalTransition,
        audit_events: Vec<AuditEvent>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(self.commit_terminal_transition_inner(terminal_transition, audit_events))
    }

    async fn commit_terminal_transition_inner(
        &self,
        terminal_transition: &turn::TurnTerminalTransition,
        audit_events: Vec<AuditEvent>,
    ) -> Result<bool> {
        let mut normalized_transition = terminal_transition.try_clone()?;
        normalized_transition.normalize_brief_settlement()?;
        let terminal_transition = &normalized_transition;
        self.validate_terminal_brief_settlement(terminal_transition)
            .await?;
        for attempt in 0..ENQUEUE_AGENT_STATE_MAX_ATTEMPTS {
            let mut mutation = self.begin_mutation().await?;
            let agent_state = {
                let guard = &mutation;
                let mut state = guard.state.clone();
                state.last_turn_terminal = Some(terminal_transition.terminal.clone());
                scheduler::clear_active_execution_projection(&mut state);
                crate::runtime_db::transitions::AgentStateMutation {
                    expected: Some(Box::new(guard.committed_state().clone())),
                    record: Box::new(state),
                }
            };
            let mut transition_audit_events = audit_events.clone();
            transition_audit_events.push(AuditEvent::legacy(
                "turn_terminal",
                serde_json::to_value(&terminal_transition.terminal)?,
            ));
            transition_audit_events.push(Self::turn_record_audit_event(
                &terminal_transition.turn_record,
            ));
            let command = crate::runtime_db::transitions::TurnTerminalTransitionCommand {
                agent_id: terminal_transition.turn_record.agent_id.clone(),
                agent_state,
                turn_record: terminal_transition.turn_record.clone_record()?,
                terminal_tool_executions: terminal_transition.terminal_tool_executions.clone(),
                audit_events: transition_audit_events,
                fault: self.take_terminal_transition_fault(),
            };
            let result = mutation
                .commit_prepared_terminal(crate::ids::audit_event_id(), command)
                .await;
            drop(mutation);
            match result {
                Ok(commit) => {
                    return Ok(self.apply_transition_commit(commit).await.applied);
                }
                Err(error) => {
                    let can_retry = attempt + 1 < ENQUEUE_AGENT_STATE_MAX_ATTEMPTS
                        && retryable_enqueue_conflict(
                            &error,
                            &terminal_transition.turn_record.agent_id,
                        );
                    if !can_retry
                        || !self
                            .refresh_enqueue_agent_state_baseline(
                                &terminal_transition.turn_record.agent_id,
                            )
                            .await?
                    {
                        return Err(error);
                    }
                }
            }
        }
        unreachable!("terminal transition OCC retry loop always returns or errors")
    }

    #[inline(never)]
    fn commit_queue_terminal_settlement_with_evidence<'a>(
        &'a self,
        record: QueueEntryRecord,
        audit_events: Vec<AuditEvent>,
        notify_scheduler: bool,
        terminal_transition: Option<&'a turn::TurnTerminalTransition>,
        agent_update: Option<TerminalAgentStateUpdate>,
        transcript_entries: Vec<TranscriptEntry>,
        brief_evidence: Vec<BriefRecord>,
        provider_pause: Option<&'a provider_admission::ProviderPauseSettlement<'a>>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(self.commit_queue_terminal_settlement_with_evidence_inner(
            record,
            audit_events,
            notify_scheduler,
            terminal_transition,
            agent_update,
            transcript_entries,
            brief_evidence,
            provider_pause,
            None,
        ))
    }

    async fn commit_queue_terminal_settlement_with_evidence_inner(
        &self,
        record: QueueEntryRecord,
        audit_events: Vec<AuditEvent>,
        notify_scheduler: bool,
        terminal_transition: Option<&turn::TurnTerminalTransition>,
        agent_update: Option<TerminalAgentStateUpdate>,
        transcript_entries: Vec<TranscriptEntry>,
        brief_evidence: Vec<BriefRecord>,
        provider_pause: Option<&provider_admission::ProviderPauseSettlement<'_>>,
        terminal_settlement_fence: Option<
            Box<crate::runtime_db::transitions::TerminalSettlementFence>,
        >,
    ) -> Result<bool> {
        #[cfg(test)]
        {
            let checkpoint = self
                .inner
                .producer_terminal_commit_checkpoint
                .lock()
                .expect("producer terminal checkpoint lock poisoned")
                .take();
            if let Some(checkpoint) = checkpoint {
                checkpoint.reached.notify_one();
                checkpoint.release.notified().await;
            }
        }
        let normalized_terminal_transition = terminal_transition
            .map(|transition| -> Result<_> {
                let mut transition = transition.try_clone()?;
                transition.normalize_brief_settlement()?;
                Ok(transition)
            })
            .transpose()?;
        let terminal_transition = normalized_terminal_transition.as_ref();
        if let Some(transition) = terminal_transition {
            self.validate_terminal_brief_settlement(transition).await?;
        }
        let prepared_completion = terminal_transition
            .and_then(|transition| transition.prepared_work_item_completion.as_ref());
        let mut prepared_wait =
            terminal_transition.and_then(|transition| transition.prepared_wait_for.clone());
        anyhow::ensure!(
            prepared_completion.is_none() || prepared_wait.is_none(),
            "terminal settlement cannot complete a WorkItem and register WaitFor together"
        );
        let operator_aborted = terminal_transition.is_some_and(|transition| {
            transition.terminal.kind == TurnTerminalKind::Aborted
                && transition.terminal.reason.as_deref() == Some("operator_aborted")
        });
        let task_result_settlement = if terminal_transition
            .is_some_and(|transition| !transition.terminal.kind.is_failure() || operator_aborted)
        {
            let guard = self.inner.agent.lock().await;
            guard
                .state
                .current_execution_binding
                .as_ref()
                .and_then(|binding| {
                    let activation_id = binding.activation_id.as_ref()?;
                    match binding.admission_provenance.as_ref()? {
                        crate::types::ExecutionAdmissionProvenance::Canonical {
                            activation_id: admitted_activation_id,
                            ..
                        } if admitted_activation_id == activation_id => {
                            Some(crate::runtime_db::task_result_settlement::TaskResultActivationSettlement {
                                activation_id: activation_id.clone(),
                                disposition: if operator_aborted || terminal_transition.is_some_and(|transition|
                                    transition.terminal.reason.as_deref()
                                        == Some("reducer_only/parent_turn_already_delivered"))
                                {
                                    crate::runtime_db::TaskResultSettlementDisposition::InvalidOrStale
                                } else {
                                    crate::runtime_db::TaskResultSettlementDisposition::ModelDelivered
                                },
                                settled_at: self.now(),
                            })
                        }
                        _ => None,
                    }
                })
        } else {
            None
        };
        let mut execution_protocol = if let Some(prepared) = prepared_completion {
            execution_protocol_completion_transition_from_prepared(
                &record,
                terminal_transition
                    .map(|transition| &transition.turn_record)
                    .expect("prepared completion requires a terminal Turn"),
                prepared,
            )?
        } else if let Some(prepared) = prepared_wait.as_deref() {
            prepared.execution_protocol.clone()
        } else if provider_pause.is_some() {
            // A winning Stop owns its attempt; defer until its branch is known.
            Default::default()
        } else {
            execution_protocol_settlement_transition_from_facts(
                &self.inner.storage,
                &self.inner.runtime_db,
                &record,
                terminal_transition.map(|transition| &*transition.turn_record),
            )?
        };
        if let Some(prepared) = prepared_completion {
            let state = prepared
                .expected_execution_protocol_state
                .as_ref()
                .ok_or_else(|| anyhow!("completion commit requires canonical execution state"))?;
            for continuation in &prepared.continuations {
                if continuation.state != crate::types::WorkItemContinuationState::Resumed {
                    continue;
                }
                let parent = state
                    .work_items
                    .get(&continuation.suspended_work_item_id)
                    .ok_or_else(|| anyhow!("completion parent execution state is missing"))?;
                let (source, outcome) = prepared
                    .continuation_resumes
                    .get(&continuation.id)
                    .context("prepared completion continuation source missing")?
                    .clone();
                execution_protocol.commands.push(
                        crate::domain::execution_protocol::ExecutionProtocolCommand::ResumeWorkItemContinuation(
                            Box::new(
                                crate::domain::execution_protocol::ResumeWorkItemContinuation {
                                    command_id: format!("completion:resume:{}", continuation.id),
                                    work_item_id: continuation.suspended_work_item_id.clone(),
                                    active_work_item_id: continuation.active_work_item_id.clone(),
                                    continuation_id: continuation.id.clone(),
                                    expected: parent.clone(),
                                    source,
                                    outcome,
                                },
                            ),
                        ),
                    );
            }
        }
        let original_audit_len = audit_events.len();
        let command = crate::runtime_db::transitions::QueueTransitionCommand {
            agent_id: record.agent_id.clone(),
            operation: crate::runtime_db::transitions::QueueOperation::Settle,
            mutation: match provider_pause {
                Some(settlement) => {
                    crate::runtime_db::transitions::QueueMutation::ParkProviderDispatch {
                        expected: self
                            .inner
                            .runtime_db
                            .queue_entries()
                            .latest(&record.message_id)?
                            .context("provider pause queue source disappeared")?,
                        record: record.clone(),
                        pause: Box::new(settlement.pause.clone()),
                        source: Box::new(settlement.source.clone()),
                    }
                }
                None => match terminal_transition
                    .and_then(|transition| transition.provider_recovery_message.as_ref())
                {
                    Some(recovery) => {
                        crate::runtime_db::transitions::QueueMutation::SettleWithProviderRecovery {
                            record: record.clone(),
                            recovery: Box::new(recovery.clone()),
                        }
                    }
                    None => crate::runtime_db::transitions::QueueMutation::Upsert(record.clone()),
                },
            },
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: terminal_transition
                .and_then(|transition| transition.provider_recovery_message.clone())
                .or_else(|| {
                    if record.status != QueueEntryStatus::Interrupted {
                        return None;
                    }
                    terminal_settlement_fence.as_deref()?.source().cloned()
                })
                .into_iter()
                .collect(),
            transcript_entries: transcript_entries
                .into_iter()
                .chain(
                    prepared_completion
                        .into_iter()
                        .flat_map(|prepared| prepared.transcript_entries.clone()),
                )
                .collect(),
            turn_record: terminal_transition
                .map(|transition| transition.turn_record.clone_record())
                .transpose()?,
            audit_events: audit_events.clone(),
            notify_scheduler,
            fault: None,
            brief_evidence: brief_evidence
                .into_iter()
                .chain(
                    prepared_completion
                        .into_iter()
                        .map(|prepared| prepared.brief.clone()),
                )
                .chain(
                    prepared_wait
                        .as_deref()
                        .into_iter()
                        .filter_map(|prepared| prepared.brief.clone()),
                )
                .collect(),
        };
        #[cfg(test)]
        if provider_pause.is_some() {
            let checkpoint = self
                .inner
                .provider_pause_commit_checkpoint
                .lock()
                .expect("provider pause checkpoint lock poisoned")
                .take();
            if let Some(checkpoint) = checkpoint {
                checkpoint.reached.notify_one();
                checkpoint.release.notified().await;
            }
        }
        for attempt in 0..ENQUEUE_AGENT_STATE_MAX_ATTEMPTS {
            // Rebuild guard-dependent fields from the current baseline.
            let mut command = command.clone();
            let mut mutation = self.begin_mutation().await?;
            // Cancellation and producer completion serialize on this guard.
            // A prepared success (including recovery/WaitFor/CompleteWorkItem)
            // has no authority over the durable cancellation decision.
            if !operator_aborted
                && self
                    .inner
                    .runtime_db
                    .operator_aborted_input(&record.agent_id, &record.message_id)?
            {
                let mut abort_fence = terminal_settlement_fence;
                if let Some(fence) = abort_fence.as_mut() {
                    fence.bind_command_abort(&self.inner.runtime_db)?;
                }
                let mut terminal = terminal_transition
                    .context("cancelled producer settlement requires its Turn")?
                    .terminal
                    .clone();
                terminal.kind = TurnTerminalKind::Aborted;
                terminal.reason = Some("operator_aborted".into());
                terminal.last_assistant_message = None;
                terminal.no_brief_reason = Some(TurnNoBriefReason::Aborted);
                terminal.completed_at = self.now();
                drop(mutation);
                // Reassemble from committed inputs, not unpublished report or
                // tool artifacts carried by the losing producer transition.
                let turn_record = self.build_turn_record(&terminal).await?;
                let cancelled = turn::TurnTerminalTransition {
                    terminal,
                    turn_record,
                    prepared_work_item_completion: None,
                    prepared_wait_for: None,
                    provider_recovery_message: None,
                    terminal_tool_executions: Vec::new(),
                };
                return Box::pin(self.commit_queue_terminal_settlement_with_evidence_inner(
                    QueueEntryRecord {
                        status: QueueEntryStatus::Aborted,
                        updated_at: self.now(),
                        ..record
                    },
                    vec![AuditEvent::legacy(
                        "message_processing_aborted",
                        serde_json::json!({
                            "message_id": cancelled.turn_record.trigger.as_ref()
                                .and_then(|trigger| trigger.message_id.as_deref()),
                            "reason": "operator_aborted",
                        }),
                    )],
                    notify_scheduler,
                    Some(&cancelled),
                    None,
                    Vec::new(),
                    Vec::new(),
                    None,
                    abort_fence,
                ))
                .await;
            }
            let mut stopped_provider_pause = false;
            if let crate::runtime_db::transitions::QueueMutation::ParkProviderDispatch {
                expected,
                ..
            } = &mut command.mutation
            {
                *expected = self
                    .inner
                    .runtime_db
                    .queue_entries()
                    .latest(&record.message_id)?
                    .context("provider pause queue source disappeared")?;
                // A committed Stop may win the dispatch before this pause
                // settles. Its Aborted queue terminal and Stop Turn stay the
                // canonical values; the pause only acknowledges them.
                stopped_provider_pause = mutation.state.status == AgentStatus::Stopped
                    && expected.status == crate::types::QueueEntryStatus::Aborted;
            }
            if stopped_provider_pause {
                let stopped_queue = match &command.mutation {
                    crate::runtime_db::transitions::QueueMutation::ParkProviderDispatch {
                        expected,
                        ..
                    } => expected.clone(),
                    _ => unreachable!("stopped provider pause keeps its queue source"),
                };
                command.mutation =
                    crate::runtime_db::transitions::QueueMutation::Upsert(stopped_queue);
                // The Stop already settled its own Turn and attempt; the pause
                // settles no Turn and no execution command on top of them.
                command.turn_record = None;
            }
            let agent_state = if stopped_provider_pause {
                // The ACK does not rewrite any Stop-owned State field.
                None
            } else {
                let guard = &mutation;
                let mut state = if provider_pause.is_some() {
                    let mut state = guard.state.clone();
                    if state.status != AgentStatus::Stopped {
                        scheduler::apply_idle_projection(&mut state, &self.inner.storage)?;
                    }
                    state.last_runtime_failure = None;
                    state
                } else if let Some(prepared) = prepared_completion {
                    rebase_prepared_completion_agent_state(prepared, guard.committed_state())?
                } else if let Some(prepared) = prepared_wait.as_deref() {
                    // A prepared wait owns a delta, not the live wake slot.
                    // In particular, final delivery can receive an inbox hint
                    // after preparation while the provider writes its report.
                    let mut state = if let Some(mutation) = prepared.command.agent_state.as_ref() {
                        rebase_committed_agent_state(
                            mutation.expected.as_deref().ok_or_else(|| {
                                anyhow!("prepared wait is missing its agent state baseline")
                            })?,
                            &mutation.record,
                            &guard.state,
                        )?
                        .0
                    } else {
                        guard.state.clone()
                    };
                    state.pending_wake_hint = guard.state.pending_wake_hint.clone();
                    state.inbox_wake = guard.state.inbox_wake.clone();
                    if prepared.delivery == crate::tool::tools::wait_for::WaitForDeliveryArg::Final
                    {
                        if let Some(brief) = prepared
                            .brief
                            .as_ref()
                            .filter(|brief| brief.kind == crate::types::BriefKind::Result)
                        {
                            advance_last_brief_at(&mut state.last_brief_at, brief.created_at);
                        }
                    }
                    state
                } else {
                    let mut state = guard.state.clone();
                    if let Some(update) = agent_update.as_ref() {
                        if state.status != AgentStatus::Stopped {
                            scheduler::apply_idle_projection(&mut state, &self.inner.storage)?;
                        }
                        if let Some(failure) = update.last_runtime_failure.as_ref() {
                            state.last_runtime_failure = Some(failure.clone());
                        }
                    }
                    state
                };
                if terminal_transition
                    .and_then(|transition| transition.provider_recovery_message.as_ref())
                    .is_some()
                {
                    state.pending = guard.queue.len() + 1;
                }
                if let Some(settlement) = provider_pause {
                    state.pending = guard.queue.len()
                        + usize::from(
                            guard
                                .queue
                                .select(|message| message.id == settlement.source.id)
                                .is_none(),
                        );
                }
                if let Some(admission) = prepared_wait
                    .as_ref()
                    .and_then(|wait| wait.command.task_result_admission.as_ref())
                {
                    state.pending = guard.queue.len()
                        + usize::from(
                            guard
                                .queue
                                .select(|message| message.id == admission.message.id)
                                .is_none(),
                        );
                    state.last_wake_reason = Some("TaskResult".into());
                    scheduler::apply_message_wake_projection(&mut state);
                }
                let agent_state = if let Some(transition) = terminal_transition {
                    if state.current_run_id.is_some()
                        && state.current_run_id == transition.turn_record.run_id
                        && state.current_turn_id.as_deref()
                            == Some(transition.terminal.turn_id.as_str())
                        && state.turn_index == transition.terminal.turn_index
                        && state
                            .current_execution_binding
                            .as_ref()
                            .is_some_and(|binding| {
                                binding.turn_id == transition.terminal.turn_id
                                    && binding.source_message_id == record.message_id
                            })
                    {
                        if prepared_wait.is_some() {
                            // Settle the wait and its run together so the
                            // normal Idle tick can consume the retained hint.
                            scheduler::apply_idle_projection(&mut state, &self.inner.storage)?;
                        } else {
                            state.current_run_id = None;
                        }
                    }
                    state.last_turn_terminal = Some(transition.terminal.clone());
                    scheduler::clear_active_execution_projection(&mut state);
                    Some(crate::runtime_db::transitions::AgentStateMutation {
                        expected: Some(Box::new(guard.committed_state().clone())),
                        record: Box::new(state.clone()),
                    })
                } else {
                    None
                };
                agent_state
            };
            command.agent_state = agent_state;
            command.audit_events = audit_events.clone();
            command.audit_events.truncate(original_audit_len);
            if let Some(settlement) = provider_pause {
                let state: &AgentState = if stopped_provider_pause {
                    &mutation.state
                } else {
                    &command
                        .agent_state
                        .as_ref()
                        .context("provider pause settlement requires agent state")?
                        .record
                };
                let (brief, events) = settlement.evidence(state)?;
                command.brief_evidence = vec![brief];
                command.audit_events.extend(events);
            }
            if !stopped_provider_pause {
                if let Some(transition) = terminal_transition {
                    command.audit_events.push(AuditEvent::legacy(
                        "turn_terminal",
                        serde_json::to_value(&transition.terminal)?,
                    ));
                    command
                        .audit_events
                        .push(Self::turn_record_audit_event(&transition.turn_record));
                    if let Some(recovery) = transition.provider_recovery_message.as_ref() {
                        command.audit_events.push(AuditEvent::legacy(
                            "recovery_enqueued",
                            serde_json::json!({
                                "agent_id": recovery.agent_id,
                                "message_id": recovery.id,
                                "source_terminal_kind": transition.terminal.kind,
                                "recovery_delay_ms": recovery.metadata.as_ref()
                                    .and_then(|metadata| metadata.get("recovery_delay_ms"))
                                    .and_then(serde_json::Value::as_u64),
                            }),
                        ));
                    }
                }
            }
            if let Some(prepared) = prepared_completion {
                command.audit_events.extend(prepared.audit_events.clone());
            }
            if let Some(prepared) = prepared_wait.as_deref() {
                command
                    .audit_events
                    .extend(prepared.command.audit_events.clone());
                if let Some(brief) = prepared.brief.as_ref() {
                    command.audit_events.push(brief_created_event_for(brief)?);
                }
                if let Some(transition) = terminal_transition {
                    self.validate_wait_for_terminal_publication(
                        transition,
                        prepared,
                        &command.audit_events,
                    )?;
                }
            }
            #[cfg(test)]
            if let Some(transition) = terminal_transition {
                self.trace_terminal_settlement(TerminalSettlementStep::Write(
                    transition.terminal.kind,
                ));
            }
            command.fault = self.take_terminal_transition_fault();
            #[cfg(test)]
            if command.fault == Some(TransitionFaultPoint::TerminalBeginBusy) {
                use crate::runtime_db::persistence::{
                    mark_persistence_failure, PersistenceCertainty, PersistenceFailurePhase,
                };
                return Err(mark_persistence_failure(
                    rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                        None,
                    )
                    .into(),
                    PersistenceCertainty::DefinitelyNotCommitted,
                    PersistenceFailurePhase::Begin,
                    None,
                ));
            }
            #[cfg(test)]
            if command.fault == Some(TransitionFaultPoint::TerminalInputEvidenceNotPrepared) {
                let scope = mutation.input_evidence_scope();
                return Err(self
                    .inner
                    .runtime_db
                    .unprepared_input_domain_error(&scope, "resident input domain")
                    .into());
            }
            let completion = prepared_completion
                .map(|prepared| {
                    let tool_execution = prepared.tool_execution.clone().ok_or_else(|| {
                        anyhow!("completion commit is missing tool execution evidence")
                    })?;
                    Ok::<_, anyhow::Error>(crate::runtime_db::transitions::CompletionTransition {
                        requires_execution_continuation: true,
                        work_items: vec![
                            crate::runtime_db::transitions::WorkItemMutation::Update {
                                record: prepared.record.clone(),
                                expected_revision: prepared.record.revision - 1,
                            },
                        ],
                        wait_conditions: prepared.wait_conditions.clone(),
                        continuation_expectations: prepared.continuation_expectations.clone(),
                        continuations: prepared.continuations.clone(),
                        tool_execution,
                        index_changes: prepared.index_changes.clone(),
                    })
                })
                .transpose()?;
            let mut prepared =
                crate::runtime_db::transitions::PreparedQueueTransition::new(command.clone());
            prepared.execution_protocol = if stopped_provider_pause {
                Default::default()
            } else if provider_pause.is_some() {
                execution_protocol_settlement_transition_from_facts(
                    &self.inner.storage,
                    &self.inner.runtime_db,
                    &record,
                    terminal_transition.map(|transition| &*transition.turn_record),
                )?
            } else {
                execution_protocol.clone()
            };
            if stopped_provider_pause {
                let settlement =
                    provider_pause.context("stopped pause has no original dispatch")?;
                let lease = self.provider_pause_control_lease(
                    settlement.source,
                    settlement.original_run_id,
                    settlement.pause,
                )?;
                let original = crate::runtime_db::control_transition::ControlStoppedRun {
                    agent_id: &settlement.source.agent_id,
                    identity_incarnation: self.inner.identity_incarnation,
                    owner_epoch: self.inner.mutation_owner.owner_epoch(),
                    run_id: settlement.original_run_id,
                    runtime_lease_id: lease.lease_id(),
                    activation_id: lease.activation_id(),
                    source: settlement.source,
                };
                prepared = prepared.with_stopped_provider_pause(&original, settlement.pause)?;
            }
            prepared.task_result_settlement = task_result_settlement.clone();
            if let Some(completion) = completion {
                prepared.completion = Some(completion);
            } else if let Some(wait) = prepared_wait.as_deref() {
                prepared.wait_registration = Some(wait.command.clone());
                prepared.task_expectation = wait.expected_task.clone();
                prepared.timer_wake_claim = wait.command.timer_wake.clone();
                prepared.terminal_tool_executions = wait
                    .tool_execution
                    .as_ref()
                    .into_iter()
                    .chain(
                        terminal_transition
                            .into_iter()
                            .flat_map(|transition| &transition.terminal_tool_executions),
                    )
                    .cloned()
                    .collect();
            } else if let Some(terminal) = terminal_transition {
                prepared.terminal_tool_executions = terminal.terminal_tool_executions.clone();
            }
            if let Some(preparation) =
                prepared_completion.and_then(|value| value.plan_preparation.as_ref())
            {
                mutation.attach_plan_preparation(preparation.clone())?;
            }
            prepared.terminal_settlement_fence = terminal_settlement_fence.clone();
            let commit = mutation
                .commit_prepared_queue(crate::ids::audit_event_id(), prepared)
                .await;
            drop(mutation);
            match commit {
                Ok(commit) => {
                    let applied = self.apply_transition_commit(commit).await.applied;
                    #[cfg(test)]
                    if command.fault == Some(TransitionFaultPoint::TerminalCommitAckLost) {
                        return Err(anyhow!("terminal commit acknowledgement lost"));
                    }
                    return Ok(applied);
                }
                Err(error) => {
                    let wait_conflict = prepared_wait.is_some()
                        && crate::runtime_db::retryable_state_transition_conflict(&error)
                            .is_some_and(|conflict| {
                                matches!(conflict.domain(), "task_wait" | "task_result_admission")
                            });
                    if wait_conflict && attempt + 1 < ENQUEUE_AGENT_STATE_MAX_ATTEMPTS {
                        let previous = prepared_wait.as_deref().expect("prepared wait conflict");
                        let condition = &previous.registration.condition;
                        let PrepareWaitForOutcome::Prepared(mut refreshed) = self
                            .prepare_wait_for_outcome_with_id(
                                &record.agent_id,
                                condition.work_item_id.clone(),
                                previous.wake,
                                condition.subject_ref.clone(),
                                condition.waiting_for.clone(),
                                previous.registration.recheck_after_ms,
                                Some(condition.id.clone()),
                            )
                            .await?
                        else {
                            return Err(error);
                        };
                        refreshed.delivery = previous.delivery;
                        refreshed.tool_execution = previous.tool_execution.clone();
                        refreshed.brief = previous.brief.clone();
                        refreshed.brief_publication_scope =
                            previous.brief_publication_scope.clone();
                        // Preparation owns wait audit events; retain only the tool/report evidence.
                        refreshed.command.audit_events.extend(
                            previous
                                .command
                                .audit_events
                                .iter()
                                .filter(|event| {
                                    matches!(
                                        event.kind.as_str(),
                                        "tool_executed" | "wait_report_request_completed"
                                    )
                                })
                                .cloned(),
                        );
                        execution_protocol = refreshed.execution_protocol.clone();
                        prepared_wait = Some(refreshed);
                        continue;
                    }
                    let can_retry = attempt + 1 < ENQUEUE_AGENT_STATE_MAX_ATTEMPTS
                        && retryable_enqueue_conflict(&error, &record.agent_id);
                    if !can_retry
                        || !self
                            .refresh_enqueue_agent_state_baseline(&record.agent_id)
                            .await?
                    {
                        return Err(error);
                    }
                }
            }
        }
        unreachable!("settlement OCC retry loop always returns or errors")
    }

    async fn restore_parked_provider_source(&self, message_id: &str) -> Result<()> {
        let mut mutation = self.begin_mutation().await?;
        // The original pause already published its source. Readback may repair
        // an unapplied projection, so it must not prepare from that candidate.
        let scope = mutation.input_evidence_scope();
        let (source, durable) = self.inner.runtime_db.read_for_preparation_labelled(
            "provider_pause.restore_parked_source",
            |tx| {
                let read =
                    crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                        .scope_read()?;
                let reader =
                    crate::runtime_db::cached_scoped_evidence_reader::CachedScopedEvidenceReader::new(
                        tx,
                        scope.clone(),
                        &read,
                        versioned_domain::ScopeLiveness::ActiveOnly,
                        read.facts().control_revision,
                    )?;
                let source = reader
                    .message_by_id(message_id)?
                    .context("parked provider source message missing")?;
                let durable = read
                    .into_facts(tx, &scope)?
                    .state
                    .map(Arc::unwrap_or_clone)
                    .context("parked provider agent state missing")?;
                Ok((source, durable))
            },
        )?;
        if mutation
            .queue
            .select(|queued| queued.id == source.id)
            .is_none()
        {
            #[cfg(test)]
            {
                let checkpoint = self
                    .inner
                    .queued_message_projection_checkpoint
                    .lock()
                    .expect("queue projection checkpoint lock poisoned")
                    .take();
                if let Some(checkpoint) = checkpoint {
                    checkpoint.reached.notify_one();
                    checkpoint.release.notified().await;
                }
            }
            mutation.queue.push(source);
        }
        // The original pause committed State and source together. Readback
        // installs that exact publication; it cannot create a second writer.
        anyhow::ensure!(
            durable.pending == mutation.queue.len(),
            "parked provider readback pending differs from committed queue"
        );
        mutation.install_durable_readback(durable).await?;
        drop(mutation);
        self.inner.notify.notify_one();
        Ok(())
    }

    fn terminal_settlement_readback(
        &self,
        record: &QueueEntryRecord,
        transition: &turn::TurnTerminalTransition,
        execution_witness: Option<&TerminalExecutionSettlementWitness>,
    ) -> Result<TerminalSettlementReadback> {
        let durable_queue = self
            .inner
            .runtime_db
            .queue_entries()
            .latest(&record.message_id)?;
        let durable_turn = self
            .inner
            .storage
            .read_turn_by_id(&transition.terminal.turn_id)?;
        let durable_execution = self
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized(&record.agent_id)?;
        let execution_committed = execution_witness.is_none_or(|witness| {
            let (Some(expected_outcome), Some(expected_attempt_state)) = (
                witness.expected_outcome.as_ref(),
                witness.expected_attempt_state,
            ) else {
                return false;
            };
            durable_execution.as_ref().is_some_and(|state| {
                state
                    .attempts
                    .get(&witness.attempt_id)
                    .is_some_and(|attempt| {
                        attempt.state == expected_attempt_state
                            && attempt.terminal_outcome_id.as_deref()
                                == Some(expected_outcome.outcome_id.as_str())
                    })
                    && state
                        .outcomes
                        .get(&expected_outcome.outcome_id)
                        .is_some_and(|stored| stored.same_terminal_as(expected_outcome))
            })
        });
        if durable_queue
            .as_ref()
            .is_some_and(|queue| queue.status == record.status)
            && durable_turn
                .as_ref()
                .is_some_and(|turn| turn.terminal == transition.turn_record.terminal)
            && execution_committed
        {
            return Ok(TerminalSettlementReadback::Committed);
        }
        let mut open_attempt_unbound_without_turn = false;
        let open_attempt_matches = execution_witness.is_some_and(|witness| {
            durable_execution.as_ref().is_some_and(|state| {
                let mut competing_attempts = state.attempts.values().filter(|attempt| {
                    attempt.turn_id.as_deref() == Some(transition.terminal.turn_id.as_str())
                        || (attempt.source_message_id.as_deref()
                            == Some(record.message_id.as_str())
                            && attempt.state
                                == crate::domain::execution_protocol::ExecutionAttemptState::Open)
                });
                let Some(attempt) = competing_attempts.next() else {
                    return false;
                };
                if competing_attempts.next().is_some() {
                    return false;
                }
                let turn_unsettled = match attempt.turn_id.as_deref() {
                    Some(bound_turn_id) => {
                        bound_turn_id == transition.terminal.turn_id
                            && durable_turn
                                .as_ref()
                                .is_some_and(|turn| turn.terminal.is_none())
                    }
                    None => match durable_turn.as_ref() {
                        Some(turn) => {
                            turn.terminal.is_none()
                                && turn
                                    .trigger
                                    .as_ref()
                                    .and_then(|trigger| trigger.message_id.as_deref())
                                    == Some(record.message_id.as_str())
                        }
                        None => {
                            open_attempt_unbound_without_turn = true;
                            true
                        }
                    },
                };
                attempt.attempt_id == witness.attempt_id
                    && attempt.state
                        == crate::domain::execution_protocol::ExecutionAttemptState::Open
                    && attempt.source_message_id.as_deref() == Some(record.message_id.as_str())
                    && attempt.terminal_outcome_id.is_none()
                    && turn_unsettled
                    && witness
                        .expected_outcome
                        .as_ref()
                        .is_none_or(|expected| !state.outcomes.contains_key(&expected.outcome_id))
            })
        });
        if durable_queue
            .as_ref()
            .is_some_and(|queue| queue.status == QueueEntryStatus::Dequeued)
            && open_attempt_matches
        {
            if !open_attempt_unbound_without_turn
                || !self.inner.runtime_db.read_for_preparation(|tx| {
                    crate::runtime_db::transitions::TerminalSettlementFence::has_open_turn_for_message_tx(
                        tx,
                        &record.agent_id,
                        &record.message_id,
                    )
                })?
            {
                return Ok(TerminalSettlementReadback::NotCommitted);
            }
        }
        Ok(TerminalSettlementReadback::Ambiguous)
    }

    #[inline(never)]
    fn commit_queue_terminal_settlement_resilient<'a>(
        &'a self,
        record: QueueEntryRecord,
        audit_events: Vec<AuditEvent>,
        terminal_transition: &'a turn::TurnTerminalTransition,
        agent_update: Option<TerminalAgentStateUpdate>,
        transcript_entries: Vec<TranscriptEntry>,
        brief_evidence: Vec<BriefRecord>,
        duration_ms: u64,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<TerminalSettlementDisposition>> + Send + 'a>,
    > {
        Box::pin(self.commit_queue_terminal_settlement_resilient_inner(
            None,
            record,
            audit_events,
            terminal_transition,
            agent_update,
            transcript_entries,
            brief_evidence,
            duration_ms,
        ))
    }

    async fn commit_queue_terminal_settlement_resilient_inner(
        &self,
        bound_failure: Option<(&MessageEnvelope, &str, &str)>,
        record: QueueEntryRecord,
        audit_events: Vec<AuditEvent>,
        terminal_transition: &turn::TurnTerminalTransition,
        agent_update: Option<TerminalAgentStateUpdate>,
        transcript_entries: Vec<TranscriptEntry>,
        brief_evidence: Vec<BriefRecord>,
        duration_ms: u64,
    ) -> Result<TerminalSettlementDisposition> {
        let open_attempt_id = crate::runtime_db::retry_reader_checkout(|| async {
            terminal_execution_open_attempt_id(&self.inner.runtime_db, &record)
        })
        .await?;
        use crate::runtime_db::persistence::{
            persistence_certainty, sqlite_extended_code, PersistenceCertainty, PersistenceFailure,
        };
        use crate::runtime_error::{is_retryable_storage_busy, StorageBusyRetry};

        // This is read-only preparation, not a possibly committed write. Retry
        // transient failures here, before attempting any terminal mutation.
        let mut witness_retry = StorageBusyRetry::new();
        let materialized_witness = loop {
            let result = crate::runtime_db::retry_reader_checkout(|| async {
                #[cfg(test)]
                {
                    let mut faults = self.inner.terminal_transition_faults.lock().unwrap();
                    if faults.front() == Some(&TransitionFaultPoint::TerminalWitnessBusy) {
                        faults.pop_front();
                        return Err(rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                            None,
                        )
                        .into());
                    }
                }
                terminal_execution_settlement_witness(
                    &self.inner.storage,
                    &self.inner.runtime_db,
                    &record,
                    terminal_transition,
                )
            })
            .await;
            match result {
                Err(error) if witness_retry.record_attempt_and_should_retry(&error) => {
                    let delay = witness_retry.next_backoff();
                    #[cfg(test)]
                    self.trace_terminal_settlement(TerminalSettlementStep::Backoff(delay));
                    tokio::time::sleep(delay).await;
                }
                other => break other,
            }
        };
        let original = bound_failure
            .map(|(message, run, attempt)| {
                crate::runtime_db::transitions::TerminalSettlementFence::for_bound_failure(
                    &self.inner.runtime_db,
                    &resident_input_evidence::InputEvidenceScope {
                        agent_id: record.agent_id.clone(),
                        identity_incarnation: self.inner.identity_incarnation,
                    },
                    &record,
                    message,
                    run,
                    &terminal_transition.terminal.turn_id,
                    attempt,
                    false,
                )
                .map(Box::new)
            })
            .transpose()?;
        let commit_intended = |fence| {
            Box::pin(self.commit_queue_terminal_settlement_with_evidence_inner(
                record.clone(),
                audit_events.clone(),
                true,
                Some(terminal_transition),
                agent_update.clone(),
                transcript_entries.clone(),
                brief_evidence.clone(),
                None,
                original.clone().or(fence),
            ))
        };
        let (mut error, execution_witness, materialization_failed) = match materialized_witness {
            Ok(materialized_witness) => {
                let execution_witness = materialized_witness.or_else(|| {
                    open_attempt_id
                        .clone()
                        .map(TerminalExecutionSettlementWitness::unmaterialized)
                });
                let Err(error) = commit_intended(None).await else {
                    return Ok(TerminalSettlementDisposition::Intended);
                };
                (error, execution_witness, false)
            }
            Err(error) => (
                error,
                open_attempt_id.map(TerminalExecutionSettlementWitness::unmaterialized),
                true,
            ),
        };
        let completed_write = !materialization_failed
            && record.status == QueueEntryStatus::Processed
            && terminal_transition.terminal.kind == TurnTerminalKind::Completed;
        let capture_fence = |retry_abort: bool| {
            let abort_retry = retry_abort.then_some(&*terminal_transition.turn_record);
            let record = &record;
            let attempt_id = execution_witness
                .as_ref()
                .map(|witness| witness.attempt_id.as_str());
            crate::runtime_db::retry_reader_checkout(move || async move {
                crate::runtime_db::transitions::TerminalSettlementFence::capture(
                    &self.inner.runtime_db,
                    record,
                    &terminal_transition.terminal.turn_id,
                    attempt_id,
                    abort_retry,
                )
            })
        };
        let mut busy_retry = StorageBusyRetry::new();
        let ambiguous = loop {
            let failure = error.downcast_ref::<PersistenceFailure>();
            let sqlite_code = sqlite_extended_code(&error);
            let phase = failure.map(|failure| failure.phase().as_str());
            let attempts = busy_retry.attempts() + 1;
            let diagnose = |disposition: &'static str| {
                tracing::warn!(
                    message_id = %record.message_id,
                    turn_id = %terminal_transition.terminal.turn_id,
                    sqlite_extended_code = sqlite_code,
                    phase,
                    attempts,
                    disposition,
                    "terminal settlement write recovery"
                );
            };
            if !materialization_failed && execution_settlement_conflict(&error)
                || completed_write
                    && error.is::<crate::runtime_db::RuntimeStateTransitionConflict>()
            {
                diagnose("state_conflict");
                return Err(error);
            }
            let readback = crate::runtime_db::retry_reader_checkout(|| async {
                self.terminal_settlement_readback(
                    &record,
                    terminal_transition,
                    execution_witness.as_ref(),
                )
            })
            .await
            .inspect_err(|_| diagnose("readback_failed"))?;
            #[cfg(test)]
            self.trace_terminal_settlement(TerminalSettlementStep::Readback(readback));
            if readback == TerminalSettlementReadback::Committed {
                diagnose("already_committed");
                return Ok(TerminalSettlementDisposition::Intended);
            }
            let ambiguous = readback == TerminalSettlementReadback::Ambiguous;
            // A failed BEGIN is as safe to retry as a confirmed callback
            // rollback. Never infer certainty from the SQLite code alone.
            let busy = is_retryable_storage_busy(&error);
            if materialization_failed
                || !busy
                || persistence_certainty(&error)
                    != Some(PersistenceCertainty::DefinitelyNotCommitted)
            {
                if ambiguous {
                    diagnose("ambiguous_try_fenced_abort");
                } else if completed_write
                    && persistence_certainty(&error) == Some(PersistenceCertainty::Indeterminate)
                {
                    diagnose("indeterminate");
                    return Err(error.context("terminal settlement persistence was indeterminate"));
                } else if completed_write && busy && sqlite_code.is_some() {
                    diagnose("rollback_unconfirmed");
                    return Err(
                        error.context("terminal settlement BUSY rollback was not confirmed")
                    );
                }
                break ambiguous;
            }
            let canceled = crate::runtime_db::retry_reader_checkout(|| async {
                self.inner
                    .runtime_db
                    .operator_aborted_input(&record.agent_id, &record.message_id)
            })
            .await
            .inspect_err(|_| diagnose("abort_fence_read_failed"))?;
            let settling_abort = record.status == QueueEntryStatus::Aborted
                && terminal_transition.terminal.kind == TurnTerminalKind::Aborted
                && terminal_transition.terminal.reason.as_deref() == Some("operator_aborted");
            if canceled && !settling_abort {
                diagnose("operator_abort_fenced");
                return Err(error.context("operator-aborted input fenced terminal settlement"));
            }
            if !busy_retry.record_attempt_and_should_retry(&error) {
                diagnose("busy_exhausted");
                break ambiguous;
            }
            let fence = if ambiguous {
                Some(Box::new(
                    capture_fence(canceled && settling_abort)
                        .await
                        .inspect_err(|_| diagnose("retry_fence_refused"))?,
                ))
            } else {
                None
            };

            diagnose("retrying");
            // The failed mutation and readback are both out of scope before backoff.
            let delay = busy_retry.next_backoff();
            #[cfg(test)]
            self.trace_terminal_settlement(TerminalSettlementStep::Backoff(delay));
            tokio::time::sleep(delay).await;
            match commit_intended(fence).await {
                Ok(_) => {
                    tracing::warn!(
                        message_id = %record.message_id,
                        turn_id = %terminal_transition.terminal.turn_id,
                        sqlite_extended_code = sqlite_code,
                        phase,
                        attempts = attempts + 1,
                        disposition = "recovered",
                        "terminal settlement write recovery"
                    );
                    return Ok(TerminalSettlementDisposition::Intended);
                }
                Err(next_error) => error = next_error,
            }
        };

        if !ambiguous
            && busy_retry.attempts() == 0
            && (crate::runtime_db::is_reader_checkout_pressure(&error)
                || (!materialization_failed
                    && terminal_transition.terminal.kind != TurnTerminalKind::Completed))
        {
            if let Err(retry_error) = commit_intended(None).await {
                if original.is_some()
                    && self.terminal_settlement_readback(
                        &record,
                        terminal_transition,
                        execution_witness.as_ref(),
                    )? == TerminalSettlementReadback::Committed
                {
                    return Ok(TerminalSettlementDisposition::Intended);
                }
                return Err(preserve_input_evidence_not_prepared_context(
                    error,
                    retry_error,
                    &format!(
                        "failed to retry confirmed-uncommitted {:?} terminal settlement",
                        terminal_transition.terminal.kind
                    ),
                ));
            }
            return Ok(TerminalSettlementDisposition::Intended);
        }

        if original.is_some() {
            return Err(error.context("unconfirmed bound failure settlement"));
        }
        let fence = match capture_fence(false).await {
            Ok(fence) => fence,
            Err(fence_error) => {
                return Err(preserve_input_evidence_not_prepared_context(
                    error,
                    fence_error,
                    "terminal settlement abort was not authorized by durable evidence",
                ));
            }
        };

        let message_id = record.message_id.clone();
        let failure_summary = Self::summarize_runtime_failure_error(&error);
        let mut fallback_terminal = crate::types::TurnTerminalRecord {
            turn_id: terminal_transition.terminal.turn_id.clone(),
            turn_index: terminal_transition.terminal.turn_index,
            kind: TurnTerminalKind::Aborted,
            reason: Some("terminal_settlement_failed".into()),
            last_assistant_message: terminal_transition.terminal.last_assistant_message.clone(),
            no_brief_reason: Some(TurnNoBriefReason::Aborted),
            checkpoint: terminal_transition.terminal.checkpoint.clone(),
            completed_at: Utc::now(),
            duration_ms,
        };
        let mut fallback_turn = self.build_turn_record(&fallback_terminal).await?;
        if !fallback_turn.produced_brief_ids.is_empty() {
            fallback_terminal.no_brief_reason = None;
        }
        fallback_turn.set_terminal(&fallback_terminal)?;
        let fallback_transition = turn::TurnTerminalTransition {
            terminal: fallback_terminal,
            turn_record: fallback_turn,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        };
        let fallback_state = TerminalAgentStateUpdate {
            last_runtime_failure: Some(RuntimeFailureSummary {
                occurred_at: Utc::now(),
                summary: failure_summary.clone(),
                phase: RuntimeFailurePhase::RuntimeTurn,
                detail_hint: Some(
                    "the intended terminal settlement was replaced by a fenced abort".into(),
                ),
                failure_artifact: None,
                daemon_pid: Some(std::process::id()),
            }),
        };
        let applied = match Box::pin(self.commit_queue_terminal_settlement_with_evidence_inner(
            QueueEntryRecord {
                status: QueueEntryStatus::Aborted,
                updated_at: Utc::now(),
                ..record
            },
            vec![
                AuditEvent::legacy(
                    "turn_terminal_settlement_failed",
                    serde_json::json!({
                        "message_id": message_id,
                        "turn_id": fallback_transition.terminal.turn_id,
                        "failed_terminal_kind": terminal_transition.terminal.kind,
                        "error": failure_summary,
                        "recovery": if ambiguous {
                            "aborted_ambiguous_settlement_with_exact_fence"
                        } else {
                            "aborted_confirmed_uncommitted_settlement"
                        },
                    }),
                ),
                AuditEvent::legacy(
                    "queue_entry_settled",
                    serde_json::json!({
                        "message_id": message_id,
                        "status": QueueEntryStatus::Aborted,
                        "reason": "terminal_settlement_failed",
                    }),
                ),
            ],
            true,
            Some(&fallback_transition),
            Some(fallback_state),
            Vec::new(),
            Vec::new(),
            None,
            Some(Box::new(fence)),
        ))
        .await
        {
            Ok(applied) => applied,
            Err(abort_error) => {
                return Err(preserve_input_evidence_not_prepared_context(
                    error,
                    abort_error,
                    "failed to commit fenced terminal settlement abort",
                ));
            }
        };
        anyhow::ensure!(applied, "fenced terminal settlement abort did not apply");
        Ok(TerminalSettlementDisposition::AbortedFallback)
    }

    async fn maybe_supersede_queued_provider_recovery(
        &self,
        superseding_message: &MessageEnvelope,
        terminal_transition: Option<&turn::TurnTerminalTransition>,
    ) -> Result<usize> {
        let Some(turn_record) = terminal_transition.map(|transition| &transition.turn_record)
        else {
            return Ok(0);
        };
        if turn_record
            .terminal
            .as_ref()
            .is_none_or(|terminal| terminal.kind != TurnTerminalKind::Completed)
        {
            return Ok(0);
        }
        let made_progress = !turn_record.produced_brief_ids.is_empty()
            || !turn_record.tool_execution_ids.is_empty()
            || !turn_record.completed_work_item_ids.is_empty()
            || !turn_record.waiting_condition_ids.is_empty();
        if !made_progress {
            return Ok(0);
        }

        let queued = self
            .inner
            .runtime_db
            .queue_entries()
            .queued_internal_followups_for_agent(&superseding_message.agent_id)?
            .into_iter()
            .filter(|(entry, _)| entry.message_id != superseding_message.id)
            .collect::<Vec<_>>();
        if queued.is_empty() {
            return Ok(0);
        }
        let turns = self
            .inner
            .runtime_db
            .turn_records()
            .recent_for_agent(&superseding_message.agent_id, usize::MAX)?;
        let mut superseded = 0;

        for (expected, recovery_message) in queued {
            let Ok(selection) = turn::TurnModelSelection::from_message(&recovery_message) else {
                continue;
            };
            let Some(recovery) = selection.recovery else {
                continue;
            };
            if recovery_message.work_item_id != turn_record.current_work_item_id {
                continue;
            }
            let source_is_earlier = turns.iter().any(|turn| {
                turn.turn_id == recovery.source_turn_id && turn.turn_index < turn_record.turn_index
            });
            if !source_is_earlier {
                continue;
            }

            let mut dropped = expected.clone();
            dropped.status = QueueEntryStatus::Dropped;
            dropped.updated_at = self.now();
            let mut guard = self.begin_mutation().await?;
            if guard
                .queue
                .select(|message| message.id == recovery_message.id)
                .is_none()
            {
                continue;
            }
            let mut next_state = guard.state.clone();
            next_state.pending = guard.queue.len().saturating_sub(1);
            let command = &crate::runtime_db::transitions::QueueTransitionCommand {
                agent_id: recovery_message.agent_id.clone(),
                operation: crate::runtime_db::transitions::QueueOperation::Settle,
                mutation: crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                    expected,
                    record: dropped,
                },
                scheduler_claim_work_item: None,
                agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                    expected: Some(Box::new(guard.committed_state().clone())),
                    record: Box::new(next_state.clone()),
                }),
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: vec![
                    AuditEvent::legacy(
                        "recovery_superseded",
                        serde_json::json!({
                            "agent_id": recovery_message.agent_id,
                            "recovery_message_id": recovery_message.id,
                            "fallback_model_ref": recovery.fallback_model_ref,
                            "source_turn_id": recovery.source_turn_id,
                            "source_message_id": recovery.source_message_id,
                            "superseding_message_id": superseding_message.id,
                            "superseding_turn_id": turn_record.turn_id,
                            "work_item_id": turn_record.current_work_item_id,
                        }),
                    ),
                    AuditEvent::legacy(
                        "queue_entry_settled",
                        serde_json::json!({
                            "message_id": recovery_message.id,
                            "message_kind": recovery_message.kind,
                            "status": QueueEntryStatus::Dropped,
                            "reason": "provider_recovery_superseded",
                        }),
                    ),
                ],
                notify_scheduler: true,
                fault: self.take_transition_fault(),
                brief_evidence: Vec::new(),
            };
            let commit = guard
                .commit_prepared_queue(
                    crate::ids::audit_event_id(),
                    crate::runtime_db::transitions::PreparedQueueTransition::new(Clone::clone(
                        command,
                    )),
                )
                .await?;
            if !commit.applied {
                continue;
            }
            drop(guard);
            self.apply_transition_commit(commit).await;
            superseded += 1;
        }

        Ok(superseded)
    }

    pub(crate) async fn persist_transcript_evidence(&self, entry: &TranscriptEntry) -> Result<()> {
        self.persist_prepared_evidence(
            crate::runtime_db::prepared_input_evidence::InputEvidenceWrite::Transcript(
                entry.clone(),
            ),
        )
        .await
    }

    pub(crate) async fn persist_tool_result_evidence(
        &self,
        record: &ToolExecutionRecord,
        event: AuditEvent,
    ) -> Result<()> {
        self.persist_prepared_evidence(
            crate::runtime_db::prepared_input_evidence::InputEvidenceWrite::ToolResult {
                record: record.clone(),
                event,
                barrier: None,
            },
        )
        .await
    }

    pub(crate) async fn persist_tool_execution_evidence(
        &self,
        record: &ToolExecutionRecord,
    ) -> Result<()> {
        self.persist_prepared_evidence(
            crate::runtime_db::prepared_input_evidence::InputEvidenceWrite::Tool(record.clone()),
        )
        .await
    }

    #[inline(never)]
    pub fn run(self) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send>> {
        Box::pin(self.run_with_startup_observation(None))
    }

    pub(crate) async fn run_with_startup_observation(
        self,
        observation: Option<crate::startup::StartupObservation>,
    ) -> Result<()> {
        self.bootstrap_with_startup_observation(observation.as_ref())
            .await?;
        if let Some(bridge) = self.inner.host_bridge.as_ref() {
            let startup = bridge.wait_for_startup_dispatch();
            tokio::pin!(startup);
            loop {
                let notified = self.inner.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !self.accepts_execution_admission() {
                    return Ok(());
                }
                tokio::select! {
                    result = &mut startup => {
                        if !result? {
                            self.retire_instance_locally("startup_recovery_failed").await;
                            return Ok(());
                        }
                        break;
                    }
                    _ = notified => {}
                }
            }
        }

        let mut resource_retry_delay = resource_refresh::CONTEXT_RESOURCE_RETRY_MIN;
        let mut idle_recheck = None;
        loop {
            #[cfg(any(test, feature = "http-test-support"))]
            let loop_gate = self.inner.run_loop_test_gate.read().await;
            // Original processing and terminal ACK finish before this boundary.
            // A retired instance cannot plan another activation or idle wake.
            if !self.accepts_execution_admission() {
                return Ok(());
            }
            if self.emit_due_task_result_recovery().await? {
                continue;
            }
            if self.emit_due_wait_recheck().await? {
                continue;
            }
            let mut waiting_replies = scheduler_executor::WaitingReplyQueue::default();
            let poll = scheduler_executor::SchedulerDecisionExecutor::new(&self)
                .poll_with_waiting_replies(&mut waiting_replies)
                .await?;
            if !matches!(
                poll,
                scheduler_executor::RunLoopPoll::ContextResourcesPending
            ) {
                resource_retry_delay = resource_refresh::CONTEXT_RESOURCE_RETRY_MIN;
            }

            let scheduled = match poll {
                scheduler_executor::RunLoopPoll::Shutdown => return Ok(()),
                scheduler_executor::RunLoopPoll::ContextPreparationInterrupted => return Ok(()),
                scheduler_executor::RunLoopPoll::Stopped(state, _queue_len) => {
                    // Stop depends only on the observed lifecycle State.
                    let decision = scheduler::SchedulerDecision::new(
                        scheduler::SchedulerDecisionKind::Stop,
                        "stopped",
                    )
                    .boundary(scheduler::SchedulerBoundary::RunLoop.as_str())
                    .liveness_only(true)
                    .evidence(format!("status={:?}", state.status));
                    self.append_scheduler_decision(&decision).await?;
                    return Ok(());
                }
                scheduler_executor::RunLoopPoll::Message(scheduled) => scheduled,
                scheduler_executor::RunLoopPoll::ContextResourcesPending => {
                    #[cfg(any(test, feature = "http-test-support"))]
                    drop(loop_gate);
                    self.wait_context_resource_retry(resource_retry_delay).await;
                    resource_retry_delay = (resource_retry_delay * 2)
                        .min(resource_refresh::CONTEXT_RESOURCE_RETRY_MAX);
                    continue;
                }
                scheduler_executor::RunLoopPoll::AuthorityBlocked => {
                    let retry_at =
                        self.now() + chrono::Duration::seconds(AUTHORITY_BLOCKED_RETRY_SECONDS);
                    #[cfg(any(test, feature = "http-test-support"))]
                    drop(loop_gate);
                    tokio::select! {
                        _ = self.inner.notify.notified() => {}
                        _ = self.inner.clock.sleep_until(retry_at) => {}
                    }
                    continue;
                }
                scheduler_executor::RunLoopPoll::Idle => {
                    let notified = self.inner.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if Box::pin(
                        self.maybe_emit_pending_system_tick_with_replies(
                            None,
                            &mut waiting_replies,
                        ),
                    )
                    .await?
                    {
                        continue;
                    }
                    let Some(idle_read) = self
                        .prepare_idle_scheduler_projection_with_replies(&mut waiting_replies)
                        .await?
                    else {
                        continue;
                    };
                    let decision = scheduler::decide_next_action(
                        &idle_read.projection,
                        scheduler::SchedulerBoundary::RunLoopIdle,
                        scheduler::SchedulerInput::Idle,
                    );
                    if !matches!(
                        decision.kind,
                        scheduler::SchedulerDecisionKind::Sleep
                            | scheduler::SchedulerDecisionKind::StayIdle
                    ) {
                        self.append_scheduler_decision(&decision).await?;
                    }
                    let next_recheck_at = [
                        self.inner
                            .runtime_db
                            .next_provider_queue_recheck_at(&idle_read.state.id)?,
                        idle_read.work.next_wait_recheck_at()?,
                        idle_read
                            .state
                            .pending_inbox_wake()
                            // A deadline can expire while preparing this read.
                            // Keep it so the loop immediately retries in that case.
                            .filter(|_| {
                                idle_read.state.projection_recovery_pause.is_none()
                                    && idle_read.state.current_run_id.is_none()
                            })
                            .and_then(|batch| batch.retry_at),
                        self.next_queued_available_retry_at(
                            idle_read.projection.queued_runnable_work_items.iter(),
                        )?,
                    ]
                    .into_iter()
                    .flatten()
                    .min();
                    let result_recheck_at = self.next_task_result_probe(&idle_read.tasks)?;
                    let next_recheck_at = match (next_recheck_at, result_recheck_at) {
                        (Some(left), Some(right)) => Some(left.min(right)),
                        (left, right) => left.or(right),
                    };
                    // A sleeping loop retains deadlines, not owned Work bodies or Pins.
                    drop(idle_read);
                    let idle_transition = scheduler_executor::SchedulerDecisionExecutor::new(&self)
                        .publish_idle_recheck(next_recheck_at, &waiting_replies, &mut idle_recheck)
                        .await?;
                    let Some(idle_transition) = idle_transition else {
                        continue;
                    };
                    if idle_transition.posture_changed {
                        self.append_state_changed_events(&idle_transition.state)
                            .await?;
                    }
                    #[cfg(any(test, feature = "http-test-support"))]
                    drop(loop_gate);
                    // Only the explicitly marked acceptance binary services private
                    // controls while otherwise idle, without changing policy deadlines.
                    #[cfg(feature = "recovery-acceptance")]
                    {
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
                        }
                        continue;
                    }
                    #[cfg(not(feature = "recovery-acceptance"))]
                    {
                        if let Some(next_recheck_at) = next_recheck_at {
                            if next_recheck_at > self.now() {
                                tokio::select! {
                                    _ = &mut notified => {}
                                    _ = self.inner.clock.sleep_until(next_recheck_at) => {}
                                }
                            }
                        } else {
                            notified.await;
                        }
                        continue;
                    }
                }
            };

            idle_recheck = None;
            let message = scheduled.message.clone();
            let original_run_id = scheduled
                .running_state
                .current_run_id
                .clone()
                .context("scheduled message has no original run identity")?;
            #[cfg(test)]
            if self
                .inner
                .fail_after_next_runtime_claim
                .swap(false, Ordering::SeqCst)
            {
                return Err(anyhow!(RuntimeError::new(
                    RuntimeErrorDomain::Storage,
                    "injected_runtime_storage_failure",
                    "injected agent runtime loop failure after queue claim",
                )
                .with_retryable(true)));
            }
            #[cfg(test)]
            if self
                .inner
                .fail_non_retryable_after_next_runtime_claim
                .swap(false, Ordering::SeqCst)
            {
                return Err(anyhow!(RuntimeError::new(
                    RuntimeErrorDomain::Runtime,
                    "injected_non_retryable_runtime_failure",
                    "injected non-retryable agent runtime loop failure after queue claim",
                )));
            }
            self.append_state_changed_events(&scheduled.running_state)
                .await?;

            let queue_wait = self
                .now()
                .signed_duration_since(scheduled.message.created_at)
                .to_std()
                .unwrap_or_default();
            let trigger_kind = scheduled
                .message
                .trigger_kind
                .map(|kind| match kind {
                    crate::types::ContinuationTriggerKind::OperatorInput => "operator_input",
                    crate::types::ContinuationTriggerKind::TaskResult => "task_result",
                    crate::types::ContinuationTriggerKind::ExternalEvent => "external_event",
                    crate::types::ContinuationTriggerKind::TimerFire => "timer_fire",
                    crate::types::ContinuationTriggerKind::InternalFollowup => "internal_followup",
                    crate::types::ContinuationTriggerKind::SystemTick => "system_tick",
                })
                .unwrap_or("unknown");
            crate::diagnostics::record_scheduler_queue_wait(trigger_kind, queue_wait);

            // Cancellation and setup failures can bypass the provider's turn timer.
            let processing_started = std::time::Instant::now();
            let original_completion = scheduled.run_completion.lease();
            let processing_result = self
                .process_message_with_plan_deferred(
                    scheduled.message,
                    scheduled.dispatch_plan,
                    &scheduled.scheduler_decision,
                )
                .await;
            let settlement = self
                .finish_scheduled_message_processing(
                    &message,
                    &original_run_id,
                    processing_started,
                    processing_result,
                )
                .await;
            drop(scheduled.run_completion);
            self.finish_original_stopped_dispatch(original_completion)
                .await?;
            settlement?;
        }
    }

    #[inline(never)]
    fn finish_scheduled_message_processing<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        original_run_id: &'a str,
        processing_started: std::time::Instant,
        processing_result: Result<turn::TurnTerminalTransition>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.finish_scheduled_message_processing_inner(
            message,
            original_run_id,
            processing_started,
            processing_result,
        ))
    }

    async fn finish_scheduled_message_processing_inner(
        &self,
        message: &MessageEnvelope,
        original_run_id: &str,
        processing_started: std::time::Instant,
        processing_result: Result<turn::TurnTerminalTransition>,
    ) -> Result<()> {
        if let Err(error) = &processing_result {
            if let Some(pause) = provider_admission::dispatch_pause(error) {
                return self
                    .settle_provider_dispatch_pause(
                        message,
                        original_run_id,
                        error,
                        pause,
                        u64::try_from(processing_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    )
                    .await;
            }
        }
        if self.original_run_was_settled_by_control_stop(message, original_run_id)? {
            // The caller retains the original completion guard across this
            // helper, then drops it before attempting ended memory recovery.
            return Ok(());
        }
        let terminal_transition = match processing_result {
            Ok(transition) => transition,
            // Preserve the claim when the reader could not run. Bootstrap will
            // settle the exact dispatch and decide whether the source may replay.
            Err(error)
                if message.kind == MessageKind::OperatorPrompt
                    && crate::runtime_db::is_reader_checkout_pressure(&error)
                    && !error
                        .downcast_ref::<crate::runtime_error::RuntimeError>()
                        .is_some_and(|report| {
                            report.descriptor().code
                                == crate::runtime_error::TOOL_RESULT_SETTLEMENT_PENDING
                        }) =>
            {
                return Err(error);
            }
            Err(err) => {
                if let Some(exit) = err.downcast_ref::<command_task::ForegroundCommandExit>() {
                    if let Err(error) = self
                        .settle_foreground_exit(message, original_run_id, processing_started, exit)
                        .await
                    {
                        if self
                            .original_run_was_settled_by_control_stop(message, original_run_id)?
                        {
                            return Ok(());
                        }
                        return Err(error).with_context(|| format!(
                            "foreground_command_exit_blocked: agent={} run={} turn={:?} tool={}; verify ownership, then use quiescent startup recovery; do not rerun the command",
                            message.agent_id, original_run_id, exit.pending.turn_id, exit.pending.id
                        ));
                    }
                    return self.finish_interrupted_dispatch(original_run_id).await;
                }
                let aborted = err.downcast_ref::<CurrentRunAborted>().cloned();
                let bound_attempt = if aborted.is_none()
                    && message.kind == MessageKind::InternalFollowup
                    && !err.is::<crate::runtime_error::IdleInputRecoveryRejection>()
                    && !provider_admission::is_parked_dispatch_rejection(&err)
                {
                    let agent = self.inner.agent.lock().await;
                    agent
                        .state
                        .current_execution_binding
                        .as_ref()
                        .filter(|binding| binding.source_message_id == message.id)
                        .and_then(|binding| binding.activation_id.clone())
                } else {
                    None
                };
                let (terminal, queue_status, mut audit_events, failure_artifacts) = if let Some(
                    aborted,
                ) =
                    aborted.as_ref()
                {
                    let duration_ms =
                        u64::try_from(processing_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let (terminal, queue_status) = if aborted.reason == "operator_aborted" {
                        (
                            self.build_turn_aborted_record(&aborted.reason, None, duration_ms)
                                .await,
                            QueueEntryStatus::Aborted,
                        )
                    } else {
                        (
                            self.build_turn_interrupted_record(&aborted.reason, None, duration_ms)
                                .await,
                            QueueEntryStatus::Interrupted,
                        )
                    };
                    (
                        terminal,
                        queue_status,
                        vec![AuditEvent::legacy(
                            "message_processing_aborted",
                            serde_json::json!({
                                "message_id": message.id.clone(),
                                "message_kind": message.kind.clone(),
                                "run_id": aborted.run_id.clone(),
                                "reason": aborted.reason.clone(),
                            }),
                        )],
                        None,
                    )
                } else {
                    let descriptor = crate::runtime_error::describe_message_error(&err);
                    let (queue_status, settlement_reason) = runtime_error_queue_settlement(
                        &message.kind,
                        runtime_generated_recovery_input(message),
                        &err,
                    );
                    let duration_ms =
                        u64::try_from(processing_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let terminal = if matches!(&queue_status, QueueEntryStatus::Interrupted) {
                        self.build_turn_interrupted_record(settlement_reason, None, duration_ms)
                            .await
                    } else {
                        self.build_turn_aborted_record(
                            if err.is::<crate::runtime_error::IdleInputRecoveryRejection>() {
                                "idle_input_recovery_rejected"
                            } else {
                                "runtime_error"
                            },
                            None,
                            duration_ms,
                        )
                        .await
                    };
                    let queue_status = if queue_status == QueueEntryStatus::Interrupted
                        && bound_attempt.is_some()
                        && followup_requires_replay_authority(message)
                    {
                        QueueEntryStatus::Quarantined
                    } else {
                        queue_status
                    };
                    error!(
                        message_id = %message.id,
                        turn_id = %terminal.turn_id,
                        domain = ?descriptor.domain,
                        code = %descriptor.code,
                        retryable = descriptor.retryable,
                        intended_status = ?queue_status,
                        settlement_reason,
                        recovery_hint = ?descriptor.recovery_hint,
                        error = %descriptor.operator_message,
                        safe_context = ?descriptor.safe_context,
                        "failed to process message"
                    );
                    let artifacts = self
                        .build_runtime_failure_artifacts(&message, &err, &terminal)
                        .await?;
                    let terminal_turn_id = terminal.turn_id.clone();
                    (
                        terminal,
                        queue_status.clone(),
                        vec![
                            AuditEvent::legacy(
                                "runtime_error",
                                serde_json::json!({
                                    "message_id": message.id.clone(),
                                    "turn_id": terminal_turn_id,
                                    "message_kind": message.kind.clone(),
                                    "domain": descriptor.domain,
                                    "code": descriptor.code,
                                    "retryable": descriptor.retryable,
                                    "error": descriptor.operator_message,
                                    "intended_status": queue_status,
                                    "settlement_reason": settlement_reason,
                                    "recovery_hint": descriptor.recovery_hint,
                                    "safe_context": descriptor.safe_context,
                                    "recovery_processing": err.is::<crate::runtime_error::IdleInputRecoveryRejection>().then(|| serde_json::json!({
                                        "queue_status": queue_status,
                                        "turn_status": "aborted",
                                        "attempt_status": "interrupted",
                                    })),
                                    "source_chain": descriptor.source_chain,
                                    "token_usage": provider_attempt_timeline(&err)
                                        .and_then(|timeline| timeline.aggregated_token_usage.clone()),
                                    "provider_attempt_timeline": provider_attempt_timeline(&err),
                                }),
                            ),
                            AuditEvent::legacy(
                                "queue_entry_settled",
                                serde_json::json!({
                                    "message_id": message.id.clone(),
                                    "message_kind": message.kind.clone(),
                                    "status": queue_status,
                                    "reason": settlement_reason,
                                    "rejection_code": err.is::<crate::runtime_error::IdleInputRecoveryRejection>().then_some(&descriptor.code),
                                    "rejection_field": err.downcast_ref::<crate::runtime_error::IdleInputRecoveryRejection>().map(|rejection| rejection.field),
                                }),
                            ),
                        ],
                        Some(artifacts),
                    )
                };
                if let Some(aborted) = aborted.as_ref() {
                    audit_events.push(AuditEvent::legacy(
                        "turn_terminal_aborted",
                        serde_json::json!({
                            "run_id": aborted.run_id,
                            "reason": aborted.reason,
                            "turn_id": terminal.turn_id,
                            "turn_index": terminal.turn_index,
                            "kind": terminal.kind,
                            "completed_at": terminal.completed_at,
                            "duration_ms": terminal.duration_ms,
                        }),
                    ));
                }
                // Setup can fail after Claim and before StartedTurn. This
                // admitted settlement owns preparation for its fallback Turn.
                {
                    let mut request = resident_work::WorkCaptureRequest::current();
                    request.include_live = false;
                    request.nonopen_limit = 0;
                    request.required_turn_ids.insert(terminal.turn_id.clone());
                    let mut mutation = self.begin_mutation().await?;
                    mutation.prepare_owner_work_request(&request).await?;
                }
                let mut turn_record = self.build_turn_record(&terminal).await?;
                if let Some(artifacts) = failure_artifacts.as_ref() {
                    turn_record.set_runtime_failure(&artifacts.descriptor)?;
                    turn_record.include_brief(&artifacts.brief.id)?;
                }
                let mut terminal = terminal;
                if failure_artifacts.is_some() {
                    terminal.no_brief_reason = None;
                    turn_record.set_terminal(&terminal)?;
                }
                let terminal_transition = turn::TurnTerminalTransition {
                    terminal,
                    turn_record,
                    prepared_work_item_completion: None,
                    prepared_wait_for: None,
                    provider_recovery_message: None,
                    terminal_tool_executions: Vec::new(),
                };
                let committed_state = TerminalAgentStateUpdate {
                    last_runtime_failure: failure_artifacts
                        .as_ref()
                        .map(|artifacts| artifacts.failure_summary.clone()),
                };
                let settlement = Box::pin(
                    self.commit_queue_terminal_settlement_resilient_inner(
                        bound_attempt
                            .as_deref()
                            .map(|id| (message, original_run_id, id)),
                        QueueEntryRecord {
                            message_id: message.id.clone(),
                            agent_id: message.agent_id.clone(),
                            priority: message.priority.clone(),
                            status: queue_status.clone(),
                            created_at: message.created_at,
                            updated_at: Utc::now(),
                        },
                        audit_events,
                        &terminal_transition,
                        Some(committed_state),
                        failure_artifacts
                            .as_ref()
                            .map(|artifacts| vec![artifacts.transcript.clone()])
                            .unwrap_or_default(),
                        failure_artifacts
                            .as_ref()
                            .map(|artifacts| vec![artifacts.brief.clone()])
                            .unwrap_or_default(),
                        u64::try_from(processing_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    ),
                )
                .await;
                match &settlement {
                    Ok(TerminalSettlementDisposition::Intended) => tracing::info!(
                        message_id = %message.id,
                        status = ?queue_status,
                        reason = ?terminal_transition.terminal.reason,
                        "message failure settlement persisted"
                    ),
                    Ok(TerminalSettlementDisposition::AbortedFallback) => tracing::warn!(
                        message_id = %message.id,
                        status = "aborted",
                        reason = "terminal_settlement_failed",
                        "message failure fallback persisted"
                    ),
                    Err(error) => {
                        let failure = describe_runtime_error(error);
                        tracing::warn!(
                            message_id = %message.id,
                            code = %failure.code,
                            safe_context = ?failure.safe_context,
                            "message failure settlement unconfirmed; reconcile durable state"
                        );
                    }
                }
                if matches!(&settlement, Ok(TerminalSettlementDisposition::Intended))
                    && provider_admission::is_parked_dispatch_rejection(&err)
                {
                    self.restore_parked_provider_source(&message.id).await?;
                }
                if let Err(error) = settlement {
                    if self.original_run_was_settled_by_control_stop(message, original_run_id)? {
                        return Ok(());
                    }
                    if execution_settlement_conflict(&error) {
                        crate::diagnostics::record_missing_terminal_turn_detected();
                        if self.recover_scheduler_bootstrap_claims().await? > 0 {
                            return Ok(());
                        }
                    }
                    return Err(error);
                }
                return self.finish_interrupted_dispatch(original_run_id).await;
            }
        };
        {
            let settlement = self
                .commit_queue_terminal_settlement_resilient(
                    QueueEntryRecord {
                        message_id: message.id.clone(),
                        agent_id: message.agent_id.clone(),
                        priority: message.priority.clone(),
                        status: QueueEntryStatus::Processed,
                        created_at: message.created_at,
                        updated_at: Utc::now(),
                    },
                    vec![AuditEvent::legacy(
                        "queue_entry_settled",
                        serde_json::json!({
                            "message_id": message.id,
                            "message_kind": message.kind,
                            "status": QueueEntryStatus::Processed,
                        }),
                    )],
                    &terminal_transition,
                    None,
                    Vec::new(),
                    Vec::new(),
                    u64::try_from(processing_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                )
                .await;
            match settlement {
                Ok(TerminalSettlementDisposition::Intended) => {}
                Ok(TerminalSettlementDisposition::AbortedFallback) => {
                    let failed_state = {
                        let mut guard = self.begin_mutation().await?;
                        if guard
                            .current_run_abort
                            .as_ref()
                            .is_some_and(|handle| handle.run_id == original_run_id)
                        {
                            guard.current_run_abort = None;
                        }
                        guard.install_transient().await?;
                        guard.state.clone()
                    };
                    self.append_state_changed_events(&failed_state).await?;
                    if !self.accepts_execution_admission() {
                        return Ok(());
                    }
                    self.maybe_commit_turn_end_work_item_transition().await?;
                    self.record_closure_decision_event(Some(true)).await?;
                    self.maybe_emit_pending_system_tick(None).await?;
                    return Ok(());
                }
                Err(error) => {
                    if self.original_run_was_settled_by_control_stop(message, original_run_id)? {
                        return Ok(());
                    }
                    if execution_settlement_conflict(&error) {
                        crate::diagnostics::record_missing_terminal_turn_detected();
                        if self.recover_scheduler_bootstrap_claims().await? > 0 {
                            return Ok(());
                        }
                    }
                    return Err(error);
                }
            }
            let processed_state = {
                let mut guard = self.begin_mutation().await?;
                if guard
                    .current_run_abort
                    .as_ref()
                    .is_some_and(|handle| handle.run_id == original_run_id)
                {
                    guard.current_run_abort = None;
                }
                guard.install_transient().await?;
                guard.state.clone()
            };
            self.append_state_changed_events(&processed_state).await?;
            if !self.accepts_execution_admission() {
                return Ok(());
            }
            self.maybe_supersede_queued_provider_recovery(message, Some(&terminal_transition))
                .await?;
        }
        Ok(())
    }

    fn original_run_was_settled_by_control_stop(
        &self,
        source: &MessageEnvelope,
        run_id: &str,
    ) -> Result<bool> {
        // The normal running path needs no extra SQLite read. An unresolved
        // gate may still have an immutable Stop receipt; reading it is not ACK
        // recovery and must not reopen that gate or install historical State.
        if self
            .inner
            .mutation_owner
            .capture()
            .ok()
            .flatten()
            .is_some_and(|root| root.state.current_run_id.as_deref() == Some(run_id))
        {
            return Ok(false);
        }
        let Some(lease) = self.inner.control_cancellations.run_for(run_id) else {
            return Ok(false);
        };
        anyhow::ensure!(
            lease.source_message_id() == source.id,
            "original run source lease changed"
        );
        self.inner.runtime_db.committed_control_stop_for_run(
            &crate::runtime_db::control_transition::ControlStoppedRun {
                agent_id: &source.agent_id,
                identity_incarnation: self.inner.identity_incarnation,
                owner_epoch: self.inner.mutation_owner.owner_epoch(),
                run_id,
                runtime_lease_id: lease.lease_id(),
                activation_id: lease.activation_id(),
                source,
            },
        )
    }

    async fn settle_foreground_exit(
        &self,
        message: &MessageEnvelope,
        run_id: &str,
        started: std::time::Instant,
        exit: &command_task::ForegroundCommandExit,
    ) -> Result<()> {
        let pending = &exit.pending;
        let binding = exit
            .binding
            .as_ref()
            .context("missing foreground execution binding")?;
        let attempt_id = binding
            .activation_id
            .as_deref()
            .context("missing foreground attempt")?;
        let state = self.capture_committed_state().await?;
        anyhow::ensure!(
            binding.source_message_id == message.id
                && state.current_execution_binding.as_ref() == Some(binding)
                && pending.turn_id.as_ref() == Some(&binding.turn_id)
                && pending.agent_id == message.agent_id
                && pending
                    .call_binding
                    .as_ref()
                    .is_some_and(|call| call.incarnation == self.instance_incarnation()),
            "foreground command identity changed before settlement"
        );
        let record = QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: message.agent_id.clone(),
            priority: message.priority.clone(),
            // Interrupted queue entries remain eligible for redelivery. The
            // Turn is interrupted, but this source must never be dispatched again.
            status: QueueEntryStatus::Aborted,
            created_at: message.created_at,
            updated_at: Utc::now(),
        };
        let fence = crate::runtime_db::transitions::TerminalSettlementFence::for_command_exit(
            &self.inner.runtime_db,
            &record,
            run_id,
            attempt_id,
            pending,
        )?;
        anyhow::ensure!(
            state.current_run_id.as_deref() == Some(run_id)
                || (state.current_run_id.is_none() && fence.has_command_abort()),
            "foreground command run changed before settlement"
        );
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let terminal = self
            .build_turn_interrupted_record("foreground_command_exit", None, duration_ms)
            .await;
        anyhow::ensure!(
            terminal.turn_id == binding.turn_id,
            "foreground Turn changed"
        );
        let transition = turn::TurnTerminalTransition {
            turn_record: self.build_turn_record(&terminal).await?,
            terminal,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        };
        let event = AuditEvent::legacy(
            "foreground_command_exit",
            serde_json::json!({
                "message_id": message.id,
                "run_id": run_id,
                "turn_id": binding.turn_id,
                "attempt_id": attempt_id,
                "tool_execution_id": pending.id,
                "call_binding": pending.call_binding,
                "reason": "external_outcome_unknown",
            }),
        );
        // Never retry a conflicting settlement without the original owner fence.
        self.commit_queue_terminal_settlement_with_evidence_inner(
            record,
            vec![event],
            true,
            Some(&transition),
            None,
            Vec::new(),
            Vec::new(),
            None,
            Some(Box::new(fence)),
        )
        .await?;
        Ok(())
    }

    async fn finish_interrupted_dispatch(&self, original_run_id: &str) -> Result<()> {
        let failed_state = {
            let mut guard = self.begin_mutation().await?;
            if guard
                .current_run_abort
                .as_ref()
                .is_some_and(|handle| handle.run_id == original_run_id)
            {
                guard.current_run_abort = None;
            }
            guard.install_transient().await?;
            guard.state.clone()
        };
        self.append_state_changed_events(&failed_state).await?;
        if !self.accepts_execution_admission() {
            return Ok(());
        }
        self.maybe_commit_turn_end_work_item_transition().await?;
        self.record_closure_decision_event(Some(true)).await?;
        self.maybe_emit_pending_system_tick(None).await?;
        // Recovery completion may leave ordinary input queued. The idle-tick
        // path intentionally refuses to consume it, so hand control back to
        // the normal scheduler poll without touching the resident queue.
        self.inner.notify.notify_one();
        Ok(())
    }

    pub(crate) async fn record_runtime_loop_failure(&self, error: &anyhow::Error) {
        let descriptor = describe_runtime_error(error);
        let summary =
            Self::summarize_runtime_failure_error(&anyhow!(descriptor.operator_message.clone()));
        let occurred_at = Utc::now();
        let agent_id = self.inner.agent.lock().await.state.id.clone();
        let released_claims = 0;
        let fenced_for_startup_quarantine = self.is_startup_quarantine_fenced();
        if let Some(committed) = error.chain().find_map(|source| {
            source.downcast_ref::<state_mutation::committed_publication::CommittedPublicationRequiresPreparation>()
        }) {
            let domains = committed.domains_csv();
            let disposition = if fenced_for_startup_quarantine
                && committed.is_post_commit_quarantine_eligible(
                    &agent_id,
                    self.inner.identity_incarnation,
                )
            {
                "post_commit_quarantined"
            } else {
                "hard_failure"
            };
            tracing::error!(
                agent_id = %agent_id,
                incarnation = self.inner.identity_incarnation,
                domain = ?descriptor.domain,
                code = %descriptor.code,
                retryable = descriptor.retryable,
                commit_certainty = committed.commit_certainty.as_str(),
                phase = committed.phase.as_str(),
                domains = %domains,
                rebuild_attempts = committed.rebuild_attempts,
                rebuild_outcome = committed.rebuild_outcome.as_str(),
                disposition,
                hard_error_reason = committed.unsafe_reason.map(|r| r.as_str()).unwrap_or("none"),
                reason_chain = ?committed.reason_chain,
                error = %descriptor.operator_message,
                "agent runtime loop failed"
            );
        } else {
            tracing::error!(
                agent_id = %agent_id,
                domain = ?descriptor.domain,
                code = %descriptor.code,
                retryable = descriptor.retryable,
                source_chain = ?descriptor.source_chain,
                error = %descriptor.operator_message,
                "agent runtime loop failed"
            );
        }
        if fenced_for_startup_quarantine {
            // Startup post-commit quarantine already fenced this instance's
            // execution/mutation admission and local producers; do not reopen
            // the fenced mutation owner to write `last_runtime_failure`.
            return;
        }
        if let Err(persist_error) = self
            .append_original_audit_event(AuditEvent::legacy(
                "agent_runtime_loop_failed",
                serde_json::json!({
                    "agent_id": agent_id,
                    "error": summary,
                    "domain": descriptor.domain,
                    "code": descriptor.code,
                    "retryable": descriptor.retryable,
                    "recovery_hint": descriptor.recovery_hint,
                    "safe_context": descriptor.safe_context,
                    "source_chain": descriptor.source_chain,
                    "recovery": "bounded_restart",
                    "released_claims": released_claims,
                }),
            ))
            .await
        {
            tracing::error!(
                agent_id = %agent_id,
                error = %persist_error,
                "failed to persist agent runtime loop failure audit event"
            );
        }
        // Failure cleanup is still a legacy whole-row writer. It must never
        // overwrite a committed posture with the pre-publication memory copy.
        let mut guard = match self.begin_mutation().await {
            Ok(guard) => guard,
            Err(owner_error) => {
                tracing::warn!(agent_id = %agent_id, error = %owner_error,
                    "skipped runtime failure state write while mutation owner is unavailable");
                return;
            }
        };
        guard.state.current_run_id = None;
        guard.current_run_abort = None;
        guard.state.last_runtime_failure = Some(RuntimeFailureSummary {
            occurred_at,
            summary,
            phase: RuntimeFailurePhase::RuntimeTurn,
            detail_hint: Some("the next host access will rebuild the runtime loop".into()),
            failure_artifact: None,
            daemon_pid: Some(std::process::id()),
        });
        if let Err(persist_error) = guard.persist_state(&self.inner.storage).await {
            tracing::error!(
                agent_id = %agent_id,
                error = %persist_error,
                "failed to persist agent runtime loop failure state"
            );
        }
    }

    async fn recover_scheduler_bootstrap_claims(&self) -> Result<usize> {
        let agent_id = self.inner.agent.lock().await.state.id.clone();
        // The first bootstrap read must yield under ordinary reader pressure.
        let execution_state = self
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized_async(&agent_id)
            .await?;
        let claimed = self
            .inner
            .runtime_db
            .queue_entries()
            .dequeued_for_preparation(&agent_id)?;
        if claimed.is_empty() {
            return Ok(0);
        }
        let bootstrapping = self.inner.bootstrap_result.lock().unwrap().is_none();
        let mut recovered = 0;

        for mut entry in claimed {
            let mut guard = self.begin_mutation().await?;
            let expected_entry = entry.clone();
            let Some(message) = self.inner.storage.read_message_by_id(&entry.message_id)? else {
                continue;
            };
            let Some(attempt) = execution_state
                .as_ref()
                .and_then(|state| execution_attempt_for_message(state, &entry.message_id))
            else {
                continue;
            };
            let attempt = attempt.clone();
            let activation_id = attempt.attempt_id.clone();
            if !attempt.binding.matches_agent_partition(&agent_id) {
                continue;
            }
            let owner = attempt.turn_owner();
            let work_item_id = attempt.binding.work_item_id().map(str::to_owned);
            let work_queue_claim = work_item_id.as_deref().is_some_and(|work_item_id| {
                matches!(
                    (&message.kind, &message.origin),
                    (MessageKind::SystemTick, MessageOrigin::System { subsystem })
                        if subsystem == "work_queue"
                ) && message.work_item_id.as_deref() == Some(work_item_id)
            });
            let (task_result_recovery, task_result_replay_fence) = if let Some(work_item_id) =
                work_item_id
                    .as_deref()
                    .filter(|_| execution_attempt_has_task_result_source(&attempt))
            {
                let task_result_recovery = exact_task_result_claim_recovery(
                    &self.inner.storage,
                    &self.inner.runtime_db,
                    &message,
                    &attempt,
                    work_item_id,
                    self.now(),
                    TaskResultClaimRecoveryAuthority::RuntimeTerminatedBootstrap,
                )?;
                match task_result_recovery {
                    TaskResultClaimRecovery::Replayable { transition, .. } => (
                        Some(transition),
                        unsettled_claim::ReplayFence::ExactReplayable,
                    ),
                    TaskResultClaimRecovery::Revoked { .. } => {
                        (None, unsettled_claim::ReplayFence::Revoked)
                    }
                    TaskResultClaimRecovery::MissingWait => {
                        (None, unsettled_claim::ReplayFence::Missing)
                    }
                    TaskResultClaimRecovery::RequiresInactiveRuntime => {
                        tracing::error!(
                            agent_id = %agent_id,
                            message_id = %entry.message_id,
                            activation_id = %activation_id,
                            "bootstrap task-result recovery unexpectedly required an inactive runtime"
                        );
                        continue;
                    }
                    TaskResultClaimRecovery::Ineligible { .. } => continue,
                }
            } else {
                (None, unsettled_claim::ReplayFence::Ambiguous)
            };

            // A replay keeps its ingress turn hint; the durable attachment
            // identifies which attempt's turn bootstrap must reconcile.
            let initial_provider_recovery = execution_state.as_ref().is_some_and(|state| {
                provider_recovery::resolve(&self.inner.storage, &message, state)
                    .is_ok_and(|source| source.is_initial_attempt(&message, &attempt))
            });
            let bound_turn = guard
                .state
                .current_execution_binding
                .as_ref()
                .filter(|binding| binding.source_message_id == message.id)
                .map(|binding| self.inner.storage.read_turn_by_id(&binding.turn_id))
                .transpose()?
                .flatten();
            let (canonical_attachment, has_batch_attachment, retired_operator_replay, open_source) =
                self.inner.runtime_db.read_for_preparation(|tx| {
                    let canonical =
                        crate::runtime_db::task_result_settlement::canonical_live_turn_id_tx(
                            tx, &attempt,
                        )?;
                    let has_batch: bool = canonical.is_some()
                        || tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM turn_records WHERE agent_id=?1 AND (
                     json_extract(payload_json,'$.idle_input_batch.activation_id')=?2 OR
                     EXISTS(SELECT 1 FROM json_each(payload_json,'$.live_input_batches') batch
                     WHERE json_extract(batch.value,'$.activation_id')=?2)))",
                            rusqlite::params![agent_id, activation_id],
                            |row| row.get(0),
                        )?;
                    let retired_operator_replay = match bound_turn.as_ref() {
                        Some(turn)
                            if bootstrapping
                                && guard.current_run_abort.is_none()
                                && canonical.as_ref().is_none_or(|id| id == &turn.turn_id) =>
                        {
                            started_dispatch::retired_operator_dispatch_can_replay(
                                tx,
                                &guard.input_evidence_scope(),
                                &guard.state,
                                &attempt,
                                &message,
                                &owner,
                                turn,
                            )?
                            .map(|safe| safe && (!has_batch || canonical.is_some()))
                        }
                        _ => None,
                    };
                    let open_source = followup_requires_replay_authority(&message)
                        && crate::runtime_db::transitions::TerminalSettlementFence::has_open_turn_for_message_tx(
                            tx, &agent_id, &message.id,
                        )?;
                    Ok((canonical, has_batch, retired_operator_replay, open_source))
                })?;
            let attachment_turn_id = canonical_attachment.or_else(|| {
                // A recovery dispatch can crash before its first batch. Close
                // only its original binding; this grants no replay admission.
                let binding = guard.state.current_execution_binding.as_ref()?;
                let turn = bound_turn.as_ref()?;
                if retired_operator_replay.is_some() {
                    return Some(turn.turn_id.clone());
                }
                let batchless_task_result_recovery =
                    message.kind == MessageKind::InternalFollowup
                    && message.authority_class == AuthorityClass::RuntimeInstruction
                    && message.admission_context == Some(AdmissionContext::RuntimeOwned)
                    && message.delivery_surface == Some(MessageDeliverySurface::RuntimeSystem)
                    && matches!(&message.origin,
                        MessageOrigin::System { subsystem } if subsystem == "task_result_recovery")
                    && attempt.source_message_id.as_deref() == Some(message.id.as_str())
                    && turn.agent_id == agent_id
                    && turn.turn_index == guard.state.turn_index
                    && turn.input_message_ids.contains(&message.id)
                    && !has_batch_attachment
                    && turn.idle_input_batch.is_none()
                    && turn.live_input_batches.is_empty();
                ((initial_provider_recovery || batchless_task_result_recovery)
                    && binding.activation_id.as_deref() == Some(activation_id.as_str())
                    && binding.source_message_id == message.id
                    && binding.owner.as_ref() == Some(&owner)
                    && guard.state.current_turn_id.as_ref() == Some(&turn.turn_id)
                    && turn.effective_owner() == owner
                    && turn.trigger.as_ref().and_then(|trigger| trigger.message_id.as_ref())
                        == Some(&message.id)
                    && matches!(binding.admission_provenance.as_ref(),
                        Some(ExecutionAdmissionProvenance::Canonical { activation_id: admitted, .. })
                            if admitted == &activation_id))
                .then(|| turn.turn_id.clone())
            });
            let bound_turn_id = bound_turn.as_ref().map(|turn| turn.turn_id.clone());
            let source_turn = attachment_turn_id
                .as_deref()
                .or(message.turn_id.as_deref())
                .map(|id| match bound_turn {
                    Some(turn) if turn.turn_id == id => Ok(Some(turn)),
                    _ => self.inner.storage.read_turn_by_id(id),
                })
                .transpose()?
                .flatten();
            let terminal_turn = source_turn.as_ref().filter(|turn| {
                turn.terminal.is_some()
                    && turn
                        .trigger
                        .as_ref()
                        .and_then(|trigger| trigger.message_id.as_deref())
                        == Some(entry.message_id.as_str())
                    && turn.effective_owner() == owner
            });
            let terminal_is_completed = terminal_turn.is_some_and(|turn| {
                turn.terminal.as_ref().is_some_and(|terminal| {
                    terminal.kind == crate::types::TurnTerminalKind::Completed
                })
            });
            let canonical_first_attempt = attempt.attempt_id
                == scheduler_executor::canonical_activation_id(&entry.message_id);
            let requires_authority = followup_requires_replay_authority(&message);
            let delivery = if attempt.has_agent_lifecycle_binding() || requires_authority {
                self.inner
                    .runtime_db
                    .agent_message_deliveries()
                    .latest_for_message(&message.id)?
                    .filter(|delivery| {
                        delivery.target_agent_id == agent_id
                            && delivery.message_id.as_deref() == Some(message.id.as_str())
                            && delivery.activation_id.as_deref() == Some(activation_id.as_str())
                    })
            } else {
                None
            };
            let current_canonical_lifecycle = delivery.is_some()
                && scheduler_executor::canonical_lifecycle_scenario_for_attempt(&message, &attempt)
                    .is_some_and(|scenario| {
                        execution_state.as_ref().is_some_and(|state| {
                            scheduler_executor::canonical_lifecycle_attempt_lineage_is_valid(
                                state,
                                &message,
                                &scenario,
                                &attempt.attempt_id,
                            )
                        })
                    });
            // Work-bound deliveries retain only their ordinary first replay.
            // A canonical activation id alone is not proof of dispatch.
            let first_work_delivery = work_item_id.is_some()
                && canonical_first_attempt
                && attempt.recovery_of_attempt_id.is_none()
                && delivery.is_some_and(|delivery| {
                    delivery.outcome == AgentMessageDeliveryOutcome::Accepted
                        && delivery.state == crate::types::AgentMessageDeliveryState::Dispatched
                        && delivery.turn_id.is_some()
                        && delivery.turn_id == attachment_turn_id
                        && delivery.turn_id == attempt.turn_id
                        && delivery.routing_context == message.routing_context
                        && delivery.caller.origin == message.origin
                        && delivery.matches_message_authority(message.authority_class)
                });
            let unresolved_followup = requires_authority
                && !current_canonical_lifecycle
                && !first_work_delivery
                && !initial_provider_recovery
                && (open_source
                    || has_batch_attachment
                    || attempt.turn_id.is_some()
                    || guard
                        .state
                        .current_execution_binding
                        .as_ref()
                        .is_some_and(|binding| binding.source_message_id == message.id));
            let interrupted_attachment = if terminal_turn.is_none()
                && matches!(
                    attempt.state,
                    crate::domain::execution_protocol::ExecutionAttemptState::Open
                        | crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
                ) {
                source_turn
                    .as_ref()
                    .filter(|turn| {
                        attachment_turn_id.as_deref() == Some(turn.turn_id.as_str())
                            && turn.terminal.is_none()
                            && (!unresolved_followup
                                || (turn.run_id.is_some()
                                    && attempt
                                        .run_id
                                        .as_ref()
                                        .is_none_or(|run| turn.run_id.as_ref() == Some(run))
                                    && bound_turn_id.as_ref().is_none_or(|id| id == &turn.turn_id)
                                    && turn.effective_owner() == owner
                                    && turn
                                        .trigger
                                        .as_ref()
                                        .and_then(|trigger| trigger.message_id.as_ref())
                                        == Some(&message.id)
                                    && attempt
                                        .turn_id
                                        .as_ref()
                                        .is_none_or(|id| id == &turn.turn_id)))
                    })
                    .cloned()
                    .map(|mut turn| {
                        let reason = if unresolved_followup {
                            "bound_followup_without_replay_authority"
                        } else if retired_operator_replay == Some(false) {
                            "runtime_recovery_operator_dispatch_uncertain"
                        } else {
                            "interrupted_queue_claim_reentry"
                        };
                        turn.terminal = Some(crate::types::TurnTerminalSummary {
                            kind: TurnTerminalKind::Interrupted,
                            reason: Some(reason.into()),
                            no_brief_reason: Some(TurnNoBriefReason::Interrupted),
                            completed_at: self.now(),
                            duration_ms: 0,
                        });
                        turn
                    })
            } else {
                None
            };
            let decision = if retired_operator_replay == Some(false)
                && interrupted_attachment.is_some()
                && attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Open
            {
                unsettled_claim::UnsettledClaimDecision::InterruptAndQuarantine {
                    reason: "runtime_recovery_operator_dispatch_uncertain",
                }
            } else {
                unsettled_claim::plan_unsettled_claim(&unsettled_claim::UnsettledClaimFacts {
                    queue_status: entry.status.clone(),
                    attempt_state: attempt.state,
                    terminal_turn_completed: terminal_turn.map(|_| terminal_is_completed),
                    replay_fence: if task_result_replay_fence
                        == unsettled_claim::ReplayFence::Revoked
                    {
                        unsettled_claim::ReplayFence::Revoked
                    } else if current_canonical_lifecycle {
                        unsettled_claim::ReplayFence::CurrentCanonicalLifecycle
                    } else if initial_provider_recovery {
                        unsettled_claim::ReplayFence::InitialProviderRecovery
                    } else if unresolved_followup {
                        unsettled_claim::ReplayFence::Ambiguous
                    } else if work_queue_claim || canonical_first_attempt {
                        unsettled_claim::ReplayFence::ExactReplayable
                    } else {
                        task_result_replay_fence
                    },
                    recovery_of_attempt_id: attempt.recovery_of_attempt_id.clone(),
                })
            };
            if let unsettled_claim::UnsettledClaimDecision::QuarantineSettled { reason } = decision
            {
                entry.status = QueueEntryStatus::Quarantined;
                entry.updated_at = self.now();
                let message_id = entry.message_id.clone();
                let execution_protocol =
                    crate::runtime_db::transitions::ExecutionProtocolTransition::default();
                let commit = guard
                    .commit_prepared_queue(crate::ids::audit_event_id(), { let mut prepared = crate::runtime_db::transitions::PreparedQueueTransition::new(Clone::clone(&crate::runtime_db::transitions::QueueTransitionCommand {
                                agent_id: agent_id.clone(),
                                operation: crate::runtime_db::transitions::QueueOperation::Settle,
                                mutation:
                                    crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                                        expected: expected_entry,
                                        record: entry,
                                    },
                                scheduler_claim_work_item: None,
                                agent_state: None,
                                message_evidence: Vec::new(),
                                transcript_entries: Vec::new(),
                                turn_record: terminal_turn.cloned(),
                                audit_events: vec![AuditEvent::legacy(
                                    "unsettled_claim_reconciled",
                                    serde_json::json!({
                                        "agent_id": agent_id,
                                        "message_id": message_id,
                                        "activation_id": activation_id,
                                        "work_item_id": work_item_id,
                                        "decision": "quarantine_settled",
                                        "reason": reason,
                                        "recovery_generation": u32::from(
                                            attempt.recovery_of_attempt_id.is_some()
                                        ),
                                        "provenance": "bootstrap_reconciliation",
                                    }),
                                )],
                                notify_scheduler: true,
                                fault: self.take_transition_fault(),
                                brief_evidence: Vec::new(),
                            })); prepared.execution_protocol = Clone::clone(&execution_protocol); prepared })
                    .await?;
                if commit.applied {
                    recovered += 1;
                    crate::diagnostics::record_unsettled_claim_recovery();
                    crate::diagnostics::record_poison_message_quarantined();
                }
                drop(guard);
                self.apply_transition_commit(commit).await;
                continue;
            }
            if let unsettled_claim::UnsettledClaimDecision::InterruptAndQuarantine { reason } =
                decision
            {
                entry.status = QueueEntryStatus::Quarantined;
                entry.updated_at = self.now();
                let message_id = entry.message_id.clone();
                let interruption = (unresolved_followup || retired_operator_replay.is_some())
                    .then_some(interrupted_attachment)
                    .flatten();
                let fence = if unresolved_followup {
                    interruption.as_ref().map(|turn| {
                        crate::runtime_db::transitions::TerminalSettlementFence::for_bound_failure(
                            &self.inner.runtime_db, &guard.input_evidence_scope(), &entry, &message,
                            turn.run_id.as_deref().context("missing bound run")?,
                            &turn.turn_id, &activation_id, true,
                        ).map(Box::new)
                    }).transpose()?
                } else {
                    None
                };
                let execution_protocol =
                    crate::runtime_db::transitions::ExecutionProtocolTransition {
                        bootstrap: None,
                        commands: vec![
                            crate::domain::execution_protocol::ExecutionProtocolCommand::Interrupt(
                                crate::domain::execution_protocol::InterruptExecution {
                                    attempt_id: attempt.attempt_id.clone(),
                                    outcome_id: format!(
                                        "outcome:interrupted:{}",
                                        attempt.attempt_id
                                    ),
                                    reason: reason.into(),
                                    interrupted_at: entry.updated_at.to_rfc3339(),
                                },
                            ),
                        ],
                    };
                let commit = guard
                    .commit_prepared_queue(crate::ids::audit_event_id(), { let mut prepared = crate::runtime_db::transitions::PreparedQueueTransition::new(Clone::clone(&crate::runtime_db::transitions::QueueTransitionCommand {
                                agent_id: agent_id.clone(),
                                operation: crate::runtime_db::transitions::QueueOperation::Settle,
                                mutation:
                                    crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                                        expected: expected_entry,
                                        record: entry,
                                    },
                                scheduler_claim_work_item: None,
                                agent_state: None,
                                message_evidence: Vec::new(),
                                transcript_entries: Vec::new(),
                                turn_record: interruption.clone(),
                                audit_events: vec![AuditEvent::legacy(
                                    "unsettled_claim_reconciled",
                                    serde_json::json!({
                                        "agent_id": agent_id,
                                        "message_id": message_id,
                                        "activation_id": activation_id,
                                        "work_item_id": work_item_id,
                                        "decision": "interrupt_and_quarantine",
                                        "reason": reason,
                                        "terminal_turn_id": interruption.as_ref().map(|turn| &turn.turn_id),
                                        "recovery_generation": u32::from(
                                            attempt.recovery_of_attempt_id.is_some()
                                        ),
                                        "provenance": "bootstrap_reconciliation",
                                    }),
                                )],
                                notify_scheduler: true,
                                fault: self.take_transition_fault(),
                                brief_evidence: Vec::new(),
                            })); prepared.execution_protocol = Clone::clone(&execution_protocol); prepared.terminal_settlement_fence = fence; prepared })
                    .await?;
                if commit.applied {
                    recovered += 1;
                    crate::diagnostics::record_unsettled_claim_recovery();
                    crate::diagnostics::record_poison_message_quarantined();
                }
                drop(guard);
                self.apply_transition_commit(commit).await;
                continue;
            }
            if attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Open
                && terminal_turn.is_none()
                && task_result_recovery.is_some()
            {
                entry.status = QueueEntryStatus::Queued;
                entry.updated_at = self.now();
                let message_id = entry.message_id.clone();
                let execution_protocol =
                    task_result_recovery.expect("TaskResult recovery was checked");
                let commit = guard
                    .commit_prepared_queue(crate::ids::audit_event_id(), { let mut prepared = crate::runtime_db::transitions::PreparedQueueTransition::new(Clone::clone(&crate::runtime_db::transitions::QueueTransitionCommand {
                            agent_id: agent_id.clone(),
                            operation: crate::runtime_db::transitions::QueueOperation::Requeue,
                            mutation:
                                crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                                    expected: expected_entry,
                                    record: entry,
                                },
                            scheduler_claim_work_item: None,
                            agent_state: None,
                            message_evidence: Vec::new(),
                            transcript_entries: Vec::new(),
                            turn_record: interrupted_attachment.clone(),
                            audit_events: vec![AuditEvent::legacy(
                                "scheduler_bootstrap_claim_recovered",
                                serde_json::json!({
                                    "agent_id": agent_id,
                                    "message_id": message_id,
                                    "activation_id": activation_id,
                                    "work_item_id": work_item_id,
                                    "queue_status": QueueEntryStatus::Queued,
                                    "recovery_outcome": "task_result_attempt_requeued_for_reentry",
                                    "provenance": "bootstrap_reconciliation",
                                }),
                            )],
                            notify_scheduler: true,
                            fault: self.take_transition_fault(),
                            brief_evidence: Vec::new(),
                        })); prepared.execution_protocol = Clone::clone(&execution_protocol); prepared })
                    .await?;
                if commit.applied {
                    recovered += 1;
                    crate::diagnostics::record_unsettled_claim_recovery();
                    guard
                        .restore_bootstrap_replay_message(&self.inner.storage, &message)
                        .await?;
                }
                drop(guard);
                self.apply_transition_commit(commit).await;
                continue;
            }
            // Execution attempt state is authoritative. Terminal attempts only
            // reconcile the retained legacy queue claim.
            if attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Settled {
                entry.status = if terminal_is_completed {
                    QueueEntryStatus::Processed
                } else {
                    QueueEntryStatus::Aborted
                };
                entry.updated_at = self.now();
                let message_id = entry.message_id.clone();
                let queue_status = entry.status.clone();
                let commit = guard.commit_prepared_queue(crate::ids::audit_event_id(), crate::runtime_db::transitions::PreparedQueueTransition::new(Clone::clone(&crate::runtime_db::transitions::QueueTransitionCommand {
                        agent_id: agent_id.clone(),
                        operation: crate::runtime_db::transitions::QueueOperation::Settle,
                        mutation:
                            crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                                expected: expected_entry,
                                record: entry,
                            },
                        scheduler_claim_work_item: None,
                        agent_state: None,
                        message_evidence: Vec::new(),
                        transcript_entries: Vec::new(),
                        turn_record: terminal_turn.cloned(),
                        audit_events: vec![AuditEvent::legacy(
                            "scheduler_bootstrap_claim_recovered",
                            serde_json::json!({
                                "agent_id": agent_id,
                                "message_id": message_id,
                                "activation_id": activation_id,
                                "work_item_id": work_item_id,
                                "queue_status": queue_status,
                                "recovery_outcome": "legacy_queue_reconciled_from_execution_settlement",
                                "terminal_turn_id": terminal_turn.map(|turn| turn.turn_id.clone()),
                                "provenance": "bootstrap_reconciliation",
                            }),
                        )],
                        notify_scheduler: true,
                        fault: self.take_transition_fault(),
                        brief_evidence: Vec::new(),
                    }))).await?;
                if commit.applied {
                    recovered += 1;
                }
                drop(guard);
                self.apply_transition_commit(commit).await;
                continue;
            }
            if matches!(
                attempt.state,
                crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
                    | crate::domain::execution_protocol::ExecutionAttemptState::ProtocolViolation
            ) {
                entry.status = QueueEntryStatus::Interrupted;
                entry.updated_at = self.now();
                let message_id = entry.message_id.clone();
                let commit = guard.commit_prepared_queue(crate::ids::audit_event_id(), crate::runtime_db::transitions::PreparedQueueTransition::new(Clone::clone(&crate::runtime_db::transitions::QueueTransitionCommand {
                        agent_id: agent_id.clone(),
                        operation: crate::runtime_db::transitions::QueueOperation::Settle,
                        mutation:
                            crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                                expected: expected_entry,
                                record: entry,
                            },
                        scheduler_claim_work_item: None,
                        agent_state: None,
                        message_evidence: Vec::new(),
                        transcript_entries: Vec::new(),
                        turn_record: terminal_turn.cloned().or(interrupted_attachment.clone()),
                        audit_events: vec![AuditEvent::legacy(
                            "scheduler_bootstrap_claim_recovered",
                            serde_json::json!({
                                "agent_id": agent_id,
                                "message_id": message_id,
                                "activation_id": activation_id,
                                "work_item_id": work_item_id,
                                "queue_status": QueueEntryStatus::Interrupted,
                                "recovery_outcome": "legacy_queue_reconciled_from_execution_interruption",
                                "terminal_turn_id": terminal_turn.map(|turn| turn.turn_id.clone()),
                                "provenance": "bootstrap_reconciliation",
                            }),
                        )],
                        notify_scheduler: true,
                        fault: self.take_transition_fault(),
                        brief_evidence: Vec::new(),
                    }))).await?;
                if commit.applied {
                    recovered += 1;
                    guard
                        .restore_bootstrap_replay_message(&self.inner.storage, &message)
                        .await?;
                }
                drop(guard);
                self.apply_transition_commit(commit).await;
                continue;
            }
            entry.status = if terminal_is_completed {
                QueueEntryStatus::Processed
            } else {
                QueueEntryStatus::Interrupted
            };
            entry.updated_at = self.now();
            let message_id = entry.message_id.clone();
            let queue_status = entry.status.clone();
            let terminal_turn_id = terminal_turn
                .or(interrupted_attachment.as_ref())
                .map(|turn| turn.turn_id.clone());
            let recovery_outcome = if terminal_is_completed {
                "settled_from_terminal_turn"
            } else {
                "attempt_interrupted_for_reentry"
            };
            let execution_protocol = execution_protocol_settlement_transition_from_facts(
                &self.inner.storage,
                &self.inner.runtime_db,
                &entry,
                terminal_turn,
            )?;
            let commit = guard
                .commit_prepared_queue(crate::ids::audit_event_id(), {
                    let mut prepared = crate::runtime_db::transitions::PreparedQueueTransition::new(
                        Clone::clone(&crate::runtime_db::transitions::QueueTransitionCommand {
                            agent_id: agent_id.clone(),
                            operation: crate::runtime_db::transitions::QueueOperation::Settle,
                            mutation:
                                crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                                    expected: expected_entry,
                                    record: entry,
                                },
                            scheduler_claim_work_item: None,
                            agent_state: None,
                            message_evidence: Vec::new(),
                            transcript_entries: Vec::new(),
                            turn_record: terminal_turn.cloned().or(interrupted_attachment),
                            audit_events: vec![AuditEvent::legacy(
                                "scheduler_bootstrap_claim_recovered",
                                serde_json::json!({
                                    "agent_id": agent_id,
                                    "message_id": message_id,
                                    "activation_id": activation_id,
                                    "work_item_id": work_item_id,
                                    "queue_status": queue_status,
                                    "recovery_outcome": recovery_outcome,
                                    "terminal_turn_id": terminal_turn_id,
                                    "provenance": "bootstrap_reconciliation",
                                }),
                            )],
                            notify_scheduler: true,
                            fault: self.take_transition_fault(),
                            brief_evidence: Vec::new(),
                        }),
                    );
                    prepared.execution_protocol = Clone::clone(&execution_protocol);
                    prepared
                })
                .await?;
            if commit.applied {
                recovered += 1;
                if !terminal_is_completed {
                    guard
                        .restore_bootstrap_replay_message(&self.inner.storage, &message)
                        .await?;
                }
            }
            drop(guard);
            self.apply_transition_commit(commit).await;
        }
        Ok(recovered)
    }

    pub(in crate::runtime) fn is_in_startup_bootstrap(&self) -> bool {
        self.inner.in_startup_bootstrap.load(Ordering::Acquire)
    }

    pub(in crate::runtime) fn try_consume_startup_rebuild_budget(
        &self,
        operation_id: &str,
    ) -> bool {
        self.inner
            .startup_rebuilt_commit_groups
            .lock()
            .expect("startup rebuild budget lock poisoned")
            .insert(operation_id.to_owned())
    }

    pub(crate) fn is_startup_quarantine_fenced(&self) -> bool {
        self.inner.startup_quarantine_fenced.load(Ordering::Acquire)
    }

    fn mark_startup_quarantine_fenced(&self) {
        self.inner
            .startup_quarantine_fenced
            .store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fn set_post_commit_fault_hooks_for_test(
        &self,
        hooks: state_mutation::committed_publication::PostCommitFaultHooks,
    ) {
        *self.inner.post_commit_fault_hooks.lock().unwrap() = hooks;
    }

    #[inline(never)]
    fn bootstrap_with_startup_observation<'a>(
        &'a self,
        observation: Option<&'a crate::startup::StartupObservation>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        // Keep startup's instrumented future out of the long-lived run frame.
        Box::pin(async move {
            struct StartupBootstrapScopeGuard<'a>(&'a AtomicBool);
            impl Drop for StartupBootstrapScopeGuard<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            // Test seam (#4988): prove the operator prompt receipt only
            // needs the durable enqueue commit, not bootstrap completion.
            #[cfg(any(test, feature = "http-test-support"))]
            if let Some(bridge) = self.inner.host_bridge.as_ref() {
                bridge
                    .wait_for_runtime_bootstrap_hold_for_test(self.instance_agent_id())
                    .await;
            }
            if let Some(bridge) = self.inner.host_bridge.as_ref() {
                observe_startup_phase(
                    observation,
                    "runtime.onboarding_gate",
                    bridge.wait_for_bootstrap_ready(),
                )
                .await?;
            }
            self.inner
                .in_startup_bootstrap
                .store(true, Ordering::Release);
            let _bootstrap_scope_guard =
                StartupBootstrapScopeGuard(&self.inner.in_startup_bootstrap);
            let bootstrap_reconcile_deadline =
                tokio::time::Instant::now() + self.bootstrap_reconcile_wait_timeout();
            let bootstrap = observe_startup_phase(observation, "runtime.bootstrap", async {
                self.reconcile_posture_observation_until(bootstrap_reconcile_deadline)
                    .await?;
                self.reconcile_loaded_control_obligations().await?;
                self.bootstrap_recovery(observation).await?;
                observe_startup_phase(
                    observation,
                    "runtime.bootstrap.scheduler",
                    scheduler_executor::SchedulerDecisionExecutor::new(self)
                        .bootstrap_recovered_until(bootstrap_reconcile_deadline),
                )
                .await?;
                observe_startup_phase(
                    observation,
                    "runtime.bootstrap.retained_claims",
                    self.recover_scheduler_bootstrap_claims(),
                )
                .await?;
                Ok(())
            })
            .await;
            drop(_bootstrap_scope_guard);
            let quarantine = match &bootstrap {
                Ok(()) => None,
                Err(error) => self.startup_quarantine_claim(error).await,
            };
            let has_committed_publication_failure = bootstrap.as_ref().err().is_some_and(|error| {
                error.chain().any(|source| {
                    source.downcast_ref::<state_mutation::committed_publication::CommittedPublicationRequiresPreparation>().is_some()
                })
            });
            if matches!(
                quarantine.as_ref().map(|claim| &claim.kind),
                Some(AgentStartupQuarantineKind::PostCommitPublicationRequiresPreparation(_))
            ) || has_committed_publication_failure
            {
                // Fence this instance immediately before waking bootstrap waiters:
                // neither a quarantined instance nor a hard-failing post-commit
                // instance may accept writes, dispatches, wakes, timers, deliveries,
                // or reopen `begin_mutation` in `record_runtime_loop_failure`.
                self.mark_startup_quarantine_fenced();
                self.close_execution_admission();
                self.close_mutation_admission();
                self.inner.control_cancellations.cancel_local_producers();
            }
            self.complete_bootstrap(&bootstrap, quarantine);
            bootstrap
        })
    }

    /// Certify a late bootstrap failure as a single local agent's startup
    /// recovery failure.
    ///
    /// Two strictly distinct paths exist:
    /// 1. Pre-commit (`AgentLocalMissingStart`): single scope matches this
    ///    active incarnation and persistence certainty is `DefinitelyNotCommitted`.
    /// 2. Post-commit (`CommittedPublicationRequiresPreparation`): confirmed
    ///    SQL commit confined to this active `(agent_id, incarnation)`, all
    ///    failed derived domains rebuildable from authoritative facts, no
    ///    unsafe/shared/cross-scope/unknown-commit reason, and obligations
    ///    preserved (#5593).
    ///
    /// Anything else returns `None` and stays fatal.
    async fn startup_quarantine_claim(
        &self,
        error: &anyhow::Error,
    ) -> Option<AgentStartupQuarantine> {
        let agent_id = self.inner.agent.lock().await.state.id.clone();
        let incarnation = self.inner.identity_incarnation;
        if let Some(local) = error.downcast_ref::<AgentLocalMissingStart>() {
            if local.agent_id != agent_id || local.incarnation != incarnation {
                return None;
            }
            let identity = self
                .inner
                .runtime_db
                .agent_identities()
                .latest(&agent_id)
                .ok()??;
            if identity.status != crate::types::AgentRegistryStatus::Active
                || identity.incarnation != incarnation
            {
                return None;
            }
            if matches!(
                crate::runtime_db::persistence_certainty(error),
                Some(certainty)
                    if certainty != crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted
            ) {
                return None;
            }
            return Some(AgentStartupQuarantine {
                agent_id,
                incarnation,
                kind: AgentStartupQuarantineKind::PreCommitMissingStart,
            });
        }
        if let Some(committed) = error.chain().find_map(|source| {
            source.downcast_ref::<state_mutation::committed_publication::CommittedPublicationRequiresPreparation>()
        }) {
            if !committed.is_post_commit_quarantine_eligible(&agent_id, incarnation) {
                return None;
            }
            if crate::runtime_db::persistence_certainty(error)
                == Some(crate::runtime_db::PersistenceCertainty::Indeterminate)
                || state_mutation::committed_publication::classify_error_unsafe_reason(error)
                    .is_some()
            {
                return None;
            }
            let identity = self
                .inner
                .runtime_db
                .agent_identities()
                .latest(&agent_id)
                .ok()??;
            if identity.status != crate::types::AgentRegistryStatus::Active
                || identity.incarnation != incarnation
            {
                return None;
            }
            return Some(AgentStartupQuarantine {
                agent_id,
                incarnation,
                kind: AgentStartupQuarantineKind::PostCommitPublicationRequiresPreparation(
                    committed.sanitized_summary(),
                ),
            });
        }
        None
    }

    #[inline(never)]
    fn bootstrap_recovery<'a>(
        &'a self,
        observation: Option<&'a crate::startup::StartupObservation>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.bootstrap_recovery_inner(observation))
    }

    async fn bootstrap_recovery_inner(
        &self,
        observation: Option<&crate::startup::StartupObservation>,
    ) -> Result<()> {
        observe_startup_phase(observation, "runtime.bootstrap.tasks", async {
            if let Some(tasks) = self.inner.recovered_tasks.lock().await.take() {
                let (tasks, _original_task_material) =
                    tasks.into_records(&self.inner.input_evidence_budget)?;
                let tasks = self.settle_deleted_task_targets(tasks).await?;
                if self.agent_state().await?.status == AgentStatus::Stopped {
                    self.interrupt_active_tasks_for_lifecycle_stop(tasks)
                        .await?;
                } else {
                    let (reattached, interrupted_tasks) =
                        self.recover_supervised_child_tasks(tasks).await?;
                    let interrupted = self.interrupt_active_tasks(interrupted_tasks).await?;
                    if !reattached.is_empty() {
                        self.append_original_audit_event(AuditEvent::legacy(
                            "supervised_child_task_monitor_reattached",
                            serde_json::json!({
                                "agent_id": self.agent_id().await?,
                                "task_ids": reattached.iter().map(|task| task.id.clone()).collect::<Vec<_>>(),
                            }),
                        )).await?;
                    }
                    drop(interrupted);
                }
            }
            Ok(())
        })
        .await?;
        observe_startup_phase(observation, "runtime.bootstrap.timers", async {
            if let Some(timers) = self.inner.recovered_timers.lock().await.take() {
                self.recover_active_timers(timers).await?;
            }
            Ok(())
        })
        .await?;
        observe_startup_phase(
            observation,
            "runtime.bootstrap.wake_hint",
            self.emit_recovered_pending_wake_hint(),
        )
        .await?;
        Ok(())
    }

    fn complete_bootstrap(&self, result: &Result<()>, quarantine: Option<AgentStartupQuarantine>) {
        let result = match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let conflict = if quarantine.is_none()
                    && crate::runtime_db::persistence_certainty(error)
                        != Some(crate::runtime_db::PersistenceCertainty::Indeterminate)
                {
                    error
                        .chain()
                        .find_map(|source| {
                            source.downcast_ref::<crate::runtime_db::RuntimeStateTransitionConflict>()
                        })
                        .filter(|conflict| {
                            conflict.retryable()
                                && conflict.domain()
                                    == crate::runtime_db::transitions::BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE
                        })
                        .cloned()
                } else {
                    None
                };
                let committed_publication = if quarantine.is_none() {
                    error
                        .chain()
                        .find_map(|source| {
                            source.downcast_ref::<state_mutation::committed_publication::CommittedPublicationRequiresPreparation>()
                        })
                        .cloned()
                } else {
                    None
                };
                Err(BootstrapFailure {
                    message: error.to_string(),
                    quarantine,
                    conflict,
                    committed_publication,
                })
            }
        };
        *self.inner.bootstrap_result.lock().unwrap() = Some(result);
        self.inner.bootstrap_notify.notify_waiters();
    }

    pub(crate) fn bootstrap_failed(&self) -> bool {
        matches!(
            self.inner.bootstrap_result.lock().unwrap().as_ref(),
            Some(Err(_))
        )
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) async fn seed_started_dispatch_turn_for_test(
        &self,
        message: MessageEnvelope,
    ) -> Result<(MessageEnvelope, String)> {
        let message = self.enqueue(message).await?;
        let scheduler_executor::RunLoopPoll::Message(scheduled) =
            scheduler_executor::SchedulerDecisionExecutor::new(self)
                .poll()
                .await?
        else {
            anyhow::bail!("seeded fixture message was not claimed");
        };
        self.begin_dispatch_turn(
            &scheduled.message,
            None,
            None,
            scheduled
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            &scheduled.dispatch_plan.prior_closure,
        )
        .await?;
        let turn_id = self
            .agent_state()
            .await?
            .current_turn_id
            .context("seeded started turn id missing")?;
        Ok((message, turn_id))
    }

    #[cfg(test)]
    pub(crate) fn set_bootstrap_inactive_queue_before_commit_hook_for_test(
        &self,
        hook: Option<BootstrapInactiveQueueBeforeCommitHook>,
    ) {
        *self
            .inner
            .bootstrap_inactive_queue_before_commit
            .lock()
            .unwrap() = hook;
    }

    #[cfg(test)]
    pub(super) fn run_bootstrap_inactive_queue_before_commit_hook_for_test(
        &self,
        scope: &resident_input_evidence::InputEvidenceScope,
    ) -> Result<()> {
        let hook = self
            .inner
            .bootstrap_inactive_queue_before_commit
            .lock()
            .unwrap()
            .clone();
        if let Some(hook) = hook {
            hook(&self.inner.runtime_db, scope)?;
        }
        Ok(())
    }

    pub async fn wait_for_bootstrap(&self) -> Result<()> {
        loop {
            let notified = self.inner.bootstrap_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(result) = self.inner.bootstrap_result.lock().unwrap().clone() {
                return result.map_err(|failure| {
                    if let Some(claim) = failure.quarantine {
                        anyhow::Error::new(claim)
                    } else if let Some(committed) = failure.committed_publication {
                        anyhow::Error::new(committed)
                            .context(format!("runtime bootstrap failed: {}", failure.message))
                    } else if let Some(conflict) = failure.conflict {
                        anyhow::Error::new(conflict)
                            .context(format!("runtime bootstrap failed: {}", failure.message))
                    } else {
                        anyhow!("runtime bootstrap failed: {}", failure.message)
                    }
                });
            }
            notified.await;
        }
    }
}

#[inline(never)]
fn observe_startup_phase<'a, T: 'a>(
    observation: Option<&'a crate::startup::StartupObservation>,
    phase: &'static str,
    future: impl std::future::Future<Output = Result<T>> + 'a,
) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<T>> + 'a>> {
    // Construct the payload's observation frame outside the caller's poll frame.
    Box::pin(observe_startup_phase_inner(observation, phase, future))
}

async fn observe_startup_phase_inner<T>(
    observation: Option<&crate::startup::StartupObservation>,
    phase: &'static str,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    // Await the payload once: separate observed/unobserved branches retain
    // multiple copies of large runtime futures in the generated state machine.
    let phase_observation = observation.map(|observation| observation.phase(phase));
    #[cfg(test)]
    if let Some(observation) = observation {
        if let Some(hook) = observation.test_hook() {
            if let Err(error) = hook(observation.clone(), phase).await {
                let result = Err(error);
                if let Some(phase_observation) = phase_observation {
                    phase_observation.finish(&result);
                }
                return result;
            }
        }
    }
    let result = future.await;
    if let Some(phase_observation) = phase_observation {
        phase_observation.finish(&result);
    }
    result
}

#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
#[cfg(test)]
mod startup_phase_tests;

fn decode_exec_command_batch_result(value: &serde_json::Value) -> Option<ExecCommandBatchResult> {
    let mut value = value.clone();
    if let serde_json::Value::Object(map) = &mut value {
        map.entry("summary_text").or_insert(serde_json::Value::Null);
        if let Some(serde_json::Value::Array(items)) = map.get_mut("items") {
            for item in items {
                if let serde_json::Value::Object(item) = item {
                    if let Some(serde_json::Value::Object(result)) = item.get_mut("result") {
                        result
                            .entry("summary_text")
                            .or_insert(serde_json::Value::Null);
                    }
                }
            }
        }
    }
    serde_json::from_value(value).ok()
}

fn command_mentions_path(command: &str, path: &Path) -> bool {
    let display = path.to_string_lossy();
    command.contains(display.as_ref())
}

fn command_skill_activation(
    command: &str,
    skill: &SkillCatalogEntry,
    workspace_anchor: &Path,
) -> Option<(PathBuf, SkillLoadReason)> {
    if command_mentions_path(command, &skill.path)
        || skill
            .path
            .strip_prefix(workspace_anchor)
            .map(|relative| command_mentions_path(command, relative))
            .unwrap_or(false)
    {
        return Some((skill.path.clone(), SkillLoadReason::ReadSkillMd));
    }

    let skill_root = skill.path.parent()?;
    let scripts_root = skill_root.join("scripts");
    for script_path in script_paths_under(&scripts_root) {
        if command_mentions_path(command, &script_path)
            || script_path
                .strip_prefix(workspace_anchor)
                .map(|relative| command_mentions_path(command, relative))
                .unwrap_or(false)
        {
            return Some((script_path, SkillLoadReason::RunSkillScript));
        }
    }

    if command_mentions_path(command, &scripts_root)
        || scripts_root
            .strip_prefix(workspace_anchor)
            .map(|relative| command_mentions_path(command, relative))
            .unwrap_or(false)
    {
        return Some((scripts_root, SkillLoadReason::RunSkillScript));
    }

    None
}

fn script_paths_under(root: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    collect_script_paths(root, &mut paths);
    paths
}

fn collect_script_paths(path: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.is_file() {
        paths.push(path.to_path_buf());
        return;
    }
    if !metadata.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        collect_script_paths(&entry.path(), paths);
    }
}

fn skill_for_activation_path<'a>(
    skills: &'a [SkillCatalogEntry],
    path: &Path,
) -> Option<&'a SkillCatalogEntry> {
    find_skill_by_entrypoint(skills, path).or_else(|| find_skill_by_script_path(skills, path))
}

#[cfg(test)]
fn current_input_summary(effective_prompt: &EffectivePrompt) -> String {
    let current_input = effective_prompt
        .context_sections
        .iter()
        .find(|section| section.name == "current_input")
        .map(|section| section.content.as_str())
        .unwrap_or_default();

    current_input
        .lines()
        .skip(1)
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .trim_start_matches("- ")
        .rsplit_once("] ")
        .map(|(_, body)| body.to_string())
        .unwrap_or_else(|| current_input.to_string())
}

fn combine_text_history(history: &[String], text_blocks: &[String]) -> Vec<String> {
    history
        .iter()
        .cloned()
        .chain(text_blocks.iter().cloned())
        .collect()
}

fn is_max_output_stop_reason(stop_reason: Option<&str>) -> bool {
    matches!(
        stop_reason,
        Some("max_tokens") | Some("max_output_tokens") | Some("model_context_window_exceeded")
    )
}

fn normalized_turn_id(turn_id: Option<&str>) -> Option<String> {
    turn_id
        .map(str::trim)
        .filter(|turn_id| !turn_id.is_empty())
        .map(ToString::to_string)
}

pub(crate) fn retryable_enqueue_conflict(error: &anyhow::Error, agent_id: &str) -> bool {
    crate::runtime_db::retryable_state_transition_conflict(error).is_some_and(|conflict| {
        (conflict.domain() == "agent_state" && conflict.record_id() == agent_id)
            || conflict.domain() == "wait_condition_trigger"
    })
}

#[cfg(any(test, feature = "http-test-support"))]
#[doc(hidden)]
pub mod http_test_support;

#[cfg(test)]
pub(crate) mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "runtime/state_mutation_2b_tests.rs"]
mod state_mutation_2b_tests;

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod orphan_registration_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "runtime/native_web_search_dispatch_tests.rs"]
mod native_web_search_dispatch_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "runtime/tests/control_stop_settlement.rs"]
mod control_stop_settlement_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "runtime/begin_turn_input_tests.rs"]
mod begin_turn_input_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "runtime/dispatch_run_projection_tests.rs"]
mod dispatch_run_projection_tests;
