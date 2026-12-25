use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::{
    execution_types::{
        WorkspaceAccessMode, WorkspaceEffectiveAccess, WorkspaceProjectionKind,
        WorkspaceUsageIntent,
    },
    model_values::ModelRouteRef,
    ActiveWorkspaceEntry, AgentExecutionDriver, AgentIdentityView, AgentLifecycleHint,
    AgentListEntry, AgentListModelSummary, AgentModelSource, AgentPostureProjection, AgentState,
    AgentStatus, AgentSummary, ChildAgentBlockedReason, ChildAgentObservabilitySnapshot,
    ChildAgentPhase, ChildAgentSummary, ClosureDecision, ClosureOutcome, RuntimeFailureSummary,
    RuntimePosture, TurnTerminalRecord, WaitingReason,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GetAgentResult {
    pub agent: SlimAgentDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AcpModelChoice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AcpThinkingChoice {
    pub value: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AcpModelSource {
    Agent,
    Profile,
    Harness,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AcpModelAttempt {
    Pending,
    Accepted,
    Confirmed,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AcpModelChoicesSource {
    Live,
    Cached,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AcpModelView {
    pub requested_model: Option<String>,
    pub source: AcpModelSource,
    pub attempt: Option<AcpModelAttempt>,
    pub failure: Option<String>,
    pub choices: Vec<AcpModelChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices_source: Option<AcpModelChoicesSource>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_refresh_choices: bool,
    pub current_model: Option<String>,
    pub last_confirmed_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_source: Option<AcpModelSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_attempt: Option<AcpModelAttempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_failure: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking_choices: Vec<AcpThinkingChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_confirmed_thinking_level: Option<String>,
}

impl AcpModelView {
    pub fn harness_default() -> Self {
        Self {
            requested_model: None,
            source: AcpModelSource::Harness,
            attempt: None,
            failure: None,
            choices: Vec::new(),
            choices_source: None,
            can_refresh_choices: false,
            current_model: None,
            last_confirmed_model: None,
            requested_thinking_level: None,
            thinking_source: None,
            thinking_attempt: None,
            thinking_failure: None,
            thinking_choices: Vec::new(),
            current_thinking_level: None,
            last_confirmed_thinking_level: None,
        }
    }
}

/// Unified driver-aware runtime model view exposed on agent list, detail, and state DTOs.
///
/// Uses an explicit `kind` string discriminator with optional typed payloads so
/// older OpenAPI/Kotlin/Swift/TypeScript clients ignore unknown future driver kinds
/// without failing deserialization.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeModelView {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<SlimAgentModelDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpModelView>,
}

impl RuntimeModelView {
    pub fn native(model: SlimAgentModelDto) -> Self {
        Self {
            kind: "native".to_string(),
            native: Some(model),
            acp: None,
        }
    }

    pub fn acp(model: AcpModelView) -> Self {
        Self {
            kind: "acp".to_string(),
            native: None,
            acp: Some(model),
        }
    }

    pub fn for_driver(
        driver: &AgentExecutionDriver,
        native: &SlimAgentModelDto,
        acp: Option<&AcpModelView>,
    ) -> Self {
        if driver.is_native() {
            Self::native(native.clone())
        } else {
            Self::acp(acp.cloned().unwrap_or_else(AcpModelView::harness_default))
        }
    }
}

/// Bounded, read-only lifecycle responsibility; never a deletion decision.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SubagentCleanupCandidate {
    pub agent_id: String,
    pub incarnation: u64,
    pub blocker: Option<String>,
    pub observed_since: Option<String>,
}

pub const DEFAULT_SUBAGENT_LIST_LIMIT: usize = 20;
pub const MAX_SUBAGENT_LIST_LIMIT: usize = 100;

/// Direct supervision discovery, not a deletion or task-completion decision.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SubagentListPage {
    pub subagents: Vec<SubagentListEntry>,
    pub limit: usize,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SubagentListEntry {
    pub agent_id: String,
    pub incarnation: u64,
    pub supervision_state: crate::AgentSupervisionState,
    pub identity_status: crate::AgentIdentityLifecycle,
    /// None means no committed runtime-state projection is available.
    pub runtime_status: Option<AgentStatus>,
    pub invocation_task: Option<SubagentInvocationTaskRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<SubagentCleanupDiagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SubagentInvocationTaskRef {
    pub task_id: String,
    pub status: Option<crate::TaskStatus>,
}

/// The first current database blocker only; DeleteAgent must recheck safety.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SubagentCleanupDiagnostic {
    pub blocker: Option<String>,
    pub observed_since: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SlimAgentDto {
    pub identity: AgentIdentityView,
    pub agent: SlimAgentRuntimeDto,
    #[serde(default)]
    pub scheduling_posture: AgentPostureProjection,
    #[serde(default)]
    pub active_task_count: usize,
    #[serde(default)]
    pub lifecycle: AgentLifecycleHint,
    pub model: SlimAgentModelDto,
    pub closure: SlimClosureDto,
    /// Configuration-level execution driver; omitted for older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_driver: Option<AgentExecutionDriver>,
    /// Unified driver-aware runtime model view; omitted for older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_model: Option<RuntimeModelView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_children: Vec<SlimChildAgentDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SlimAgentRuntimeDto {
    pub id: String,
    /// Last confirmed ACP harness model, separate from Holon's provider routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_current_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_model: Option<Box<AcpModelView>>,
    pub status: AgentStatus,
    pub sleeping_until: Option<DateTime<Utc>>,
    pub current_run_id: Option<String>,
    pub pending: usize,
    pub last_wake_reason: Option<String>,
    pub last_brief_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub attached_workspaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_workspace_entry: Option<SlimActiveWorkspaceDto>,
    #[serde(default)]
    pub turn_index: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_turn_work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_work_item_id: Option<String>,
    /// Active turn-local provider cooldown wait, when one is in flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_cooldown_wait: Option<crate::ProviderCooldownWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_terminal: Option<TurnTerminalRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_runtime_failure: Option<RuntimeFailureSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SlimActiveWorkspaceDto {
    pub workspace_id: String,
    pub workspace_anchor: String,
    pub execution_root_id: String,
    pub execution_root: String,
    pub projection_kind: WorkspaceProjectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<WorkspaceUsageIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_access: Option<WorkspaceEffectiveAccess>,
    /// Legacy compatibility field: emitted only as `shared_read` for read-only
    /// selections; never emitted as `exclusive_write` by non-exclusive servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<WorkspaceAccessMode>,
    pub cwd: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SlimAgentModelDto {
    pub source: AgentModelSource,
    #[schemars(with = "String")]
    pub runtime_default_model: ModelRouteRef,
    #[schemars(with = "String")]
    pub effective_model: ModelRouteRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub requested_model: Option<ModelRouteRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub active_model: Option<ModelRouteRef>,
    #[serde(default)]
    pub fallback_active: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub effective_fallback_models: Vec<ModelRouteRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub override_model: Option<ModelRouteRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_service_tier: Option<crate::model_values::ServiceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_service_tier: Option<crate::model_values::ServiceTier>,
}

impl From<&AgentListModelSummary> for SlimAgentModelDto {
    fn from(model: &AgentListModelSummary) -> Self {
        Self {
            source: model.source.clone(),
            runtime_default_model: model.runtime_default_model.clone(),
            effective_model: model.effective_model.clone(),
            requested_model: model.requested_model.clone(),
            active_model: model.active_model.clone(),
            fallback_active: model.fallback_active,
            effective_fallback_models: model.effective_fallback_models.clone(),
            override_model: model.override_model.clone(),
            override_reasoning_effort: model.override_reasoning_effort.clone(),
            override_service_tier: model.override_service_tier,
            effective_service_tier: model.effective_service_tier,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SlimClosureDto {
    pub outcome: ClosureOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<WaitingReason>,
    pub runtime_posture: RuntimePosture,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SlimChildAgentDto {
    pub identity: AgentIdentityView,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_run_id: Option<String>,
    pub pending: usize,
    pub active_task_count: usize,
    pub observability: SlimChildObservabilityDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SlimChildObservabilityDto {
    pub phase: ChildAgentPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<ChildAgentBlockedReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<WaitingReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_progress_brief: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result_brief: Option<String>,
}

impl From<&AgentSummary> for SlimAgentDto {
    fn from(summary: &AgentSummary) -> Self {
        let model: SlimAgentModelDto = (&summary.model).into();
        let runtime_model = Some(RuntimeModelView::for_driver(
            &summary.agent.execution_driver,
            &model,
            summary.agent.acp_model.as_deref(),
        ));
        Self {
            identity: summary.identity.clone(),
            agent: (&summary.agent).into(),
            scheduling_posture: summary.scheduling_posture.clone(),
            active_task_count: summary.active_task_count,
            lifecycle: summary.lifecycle.clone(),
            model,
            closure: (&summary.closure).into(),
            execution_driver: Some(summary.agent.execution_driver.clone()),
            runtime_model,
            active_children: summary.active_children.iter().map(Into::into).collect(),
        }
    }
}

impl From<&AgentState> for SlimAgentRuntimeDto {
    fn from(agent: &AgentState) -> Self {
        Self {
            id: agent.id.clone(),
            acp_current_model: agent
                .acp_session_state
                .as_ref()
                .and_then(|session| session.current_model.clone()),
            acp_model: agent.acp_model.clone(),
            status: agent.status.clone(),
            sleeping_until: agent.sleeping_until,
            current_run_id: agent.current_run_id.clone(),
            pending: agent.pending,
            last_wake_reason: agent.last_wake_reason.clone(),
            last_brief_at: agent.last_brief_at,
            attached_workspaces: agent.attached_workspaces.clone(),
            active_workspace_entry: agent.active_workspace_entry.as_ref().map(Into::into),
            turn_index: agent.turn_index,
            current_turn_id: agent.current_turn_id.clone(),
            current_turn_work_item_id: agent.current_turn_work_item_id.clone(),
            current_work_item_id: agent.current_work_item_id.clone(),
            provider_cooldown_wait: agent.provider_cooldown_wait.clone(),
            last_turn_terminal: None,
            last_runtime_failure: None,
        }
    }
}

impl From<AgentState> for SlimAgentRuntimeDto {
    fn from(agent: AgentState) -> Self {
        Self {
            id: agent.id,
            acp_current_model: agent
                .acp_session_state
                .and_then(|session| session.current_model),
            acp_model: agent.acp_model,
            status: agent.status,
            sleeping_until: agent.sleeping_until,
            current_run_id: agent.current_run_id,
            pending: agent.pending,
            last_wake_reason: agent.last_wake_reason,
            last_brief_at: agent.last_brief_at,
            attached_workspaces: agent.attached_workspaces,
            active_workspace_entry: agent.active_workspace_entry.as_ref().map(Into::into),
            turn_index: agent.turn_index,
            current_turn_id: agent.current_turn_id,
            current_turn_work_item_id: agent.current_turn_work_item_id,
            current_work_item_id: agent.current_work_item_id,
            provider_cooldown_wait: agent.provider_cooldown_wait,
            last_turn_terminal: None,
            last_runtime_failure: None,
        }
    }
}

impl From<&ActiveWorkspaceEntry> for SlimActiveWorkspaceDto {
    fn from(workspace: &ActiveWorkspaceEntry) -> Self {
        let intent = workspace.usage_intent();
        Self {
            workspace_id: workspace.workspace_id.clone(),
            workspace_anchor: workspace.workspace_anchor.display().to_string(),
            execution_root_id: workspace.execution_root_id.clone(),
            execution_root: workspace.execution_root.display().to_string(),
            projection_kind: workspace.projection_kind,
            intent: Some(intent),
            exclusive: Some(false),
            effective_access: None,
            access_mode: intent.to_wire_legacy_access_mode(),
            cwd: workspace.cwd.display().to_string(),
        }
    }
}

impl From<&crate::AgentModelState> for SlimAgentModelDto {
    fn from(model: &crate::AgentModelState) -> Self {
        Self {
            source: model.source.clone(),
            runtime_default_model: model.runtime_default_model.clone(),
            effective_model: model.effective_model.clone(),
            requested_model: model.requested_model.clone(),
            active_model: model.active_model.clone(),
            fallback_active: model.fallback_active,
            effective_fallback_models: model.effective_fallback_models.clone(),
            override_model: model.override_model.clone(),
            override_reasoning_effort: model.override_reasoning_effort.clone(),
            override_service_tier: model.override_service_tier,
            effective_service_tier: model.effective_service_tier,
        }
    }
}

impl From<crate::AgentModelState> for SlimAgentModelDto {
    fn from(model: crate::AgentModelState) -> Self {
        Self {
            source: model.source,
            runtime_default_model: model.runtime_default_model,
            effective_model: model.effective_model,
            requested_model: model.requested_model,
            active_model: model.active_model,
            fallback_active: model.fallback_active,
            effective_fallback_models: model.effective_fallback_models,
            override_model: model.override_model,
            override_reasoning_effort: model.override_reasoning_effort,
            override_service_tier: model.override_service_tier,
            effective_service_tier: model.effective_service_tier,
        }
    }
}

impl From<&ClosureDecision> for SlimClosureDto {
    fn from(closure: &ClosureDecision) -> Self {
        Self {
            outcome: closure.outcome,
            waiting_reason: closure.waiting_reason,
            runtime_posture: closure.runtime_posture,
        }
    }
}

impl From<&ChildAgentSummary> for SlimChildAgentDto {
    fn from(child: &ChildAgentSummary) -> Self {
        Self {
            identity: child.identity.clone(),
            status: child.status.clone(),
            current_run_id: child.current_run_id.clone(),
            pending: child.pending,
            active_task_count: child.active_task_count,
            observability: (&child.observability).into(),
        }
    }
}

impl From<&ChildAgentObservabilitySnapshot> for SlimChildObservabilityDto {
    fn from(observability: &ChildAgentObservabilitySnapshot) -> Self {
        Self {
            phase: observability.phase.clone(),
            blocked_reason: observability.blocked_reason.clone(),
            waiting_reason: observability.waiting_reason,
            current_work_item_id: observability.current_work_item_id.clone(),
            work_summary: observability.work_summary.clone(),
            last_progress_brief: observability.last_progress_brief.clone(),
            last_result_brief: observability.last_result_brief.clone(),
        }
    }
}

impl SlimAgentDto {
    pub fn into_agent_summary(self) -> AgentSummary {
        let active_workspace_entry = self.agent.active_workspace_entry.clone().map(Into::into);
        let model = AgentListModelSummary {
            source: self.model.source,
            runtime_default_model: self.model.runtime_default_model,
            effective_model: self.model.effective_model,
            requested_model: self.model.requested_model,
            active_model: self.model.active_model,
            fallback_active: self.model.fallback_active,
            effective_fallback_models: self.model.effective_fallback_models,
            override_model: self.model.override_model,
            override_reasoning_effort: self.model.override_reasoning_effort,
            override_service_tier: self.model.override_service_tier,
            effective_service_tier: self.model.effective_service_tier,
        };
        let mut summary = AgentListEntry {
            roster: Default::default(),
            observation: None,
            identity: self.identity,
            status: self.agent.status.clone(),
            scheduling_posture: self.scheduling_posture,
            lifecycle: self.lifecycle,
            pending: self.agent.pending,
            current_run_id: self.agent.current_run_id.clone(),
            waiting_reason: self.closure.waiting_reason,
            model,
            execution_driver: self.execution_driver.clone(),
            runtime_model: self.runtime_model.clone(),
            active_workspace_entry,
            attached_workspaces: Vec::new(),
        }
        .into_agent_summary_placeholder();
        // This is an internal TUI projection, not a full domain roundtrip. Fields omitted from
        // SlimAgentRuntimeDto intentionally retain placeholder defaults; transported fields must
        // be assigned explicitly here.
        summary.agent.id = self.agent.id;
        summary.agent.status = self.agent.status;
        summary.agent.sleeping_until = self.agent.sleeping_until;
        summary.agent.current_run_id = self.agent.current_run_id;
        summary.agent.pending = self.agent.pending;
        summary.agent.last_wake_reason = self.agent.last_wake_reason;
        summary.agent.last_brief_at = self.agent.last_brief_at;
        summary.agent.attached_workspaces = self.agent.attached_workspaces;
        summary.agent.turn_index = self.agent.turn_index;
        summary.agent.current_turn_id = self.agent.current_turn_id;
        summary.agent.current_turn_work_item_id = self.agent.current_turn_work_item_id;
        summary.agent.current_work_item_id = self.agent.current_work_item_id;
        summary.agent.last_turn_terminal = self.agent.last_turn_terminal;
        summary.agent.last_runtime_failure = self.agent.last_runtime_failure;
        if let Some(driver) = self.execution_driver {
            summary.agent.execution_driver = driver;
        }
        summary.provider_cooldown_wait = self.agent.provider_cooldown_wait;
        summary.active_task_count = self.active_task_count;
        summary.closure = ClosureDecision {
            outcome: self.closure.outcome,
            waiting_reason: self.closure.waiting_reason,
            work_signal: None,
            runtime_posture: self.closure.runtime_posture,
            evidence: Vec::new(),
        };
        summary.active_children = self.active_children.into_iter().map(Into::into).collect();
        summary
    }
}

impl From<SlimActiveWorkspaceDto> for ActiveWorkspaceEntry {
    fn from(workspace: SlimActiveWorkspaceDto) -> Self {
        let access_mode = workspace
            .intent
            .map(WorkspaceUsageIntent::to_persisted_access_mode)
            .or(workspace.access_mode)
            .unwrap_or(WorkspaceAccessMode::SharedRead);
        Self {
            workspace_id: workspace.workspace_id,
            workspace_anchor: PathBuf::from(workspace.workspace_anchor),
            execution_root_id: workspace.execution_root_id,
            execution_root: PathBuf::from(workspace.execution_root),
            projection_kind: workspace.projection_kind,
            access_mode,
            cwd: PathBuf::from(workspace.cwd),
            occupancy_id: None,
            projection_metadata: None,
        }
    }
}

impl From<SlimChildAgentDto> for ChildAgentSummary {
    fn from(child: SlimChildAgentDto) -> Self {
        Self {
            identity: child.identity,
            status: child.status,
            current_run_id: child.current_run_id,
            pending: child.pending,
            active_task_count: child.active_task_count,
            observability: child.observability.into(),
        }
    }
}

impl From<SlimChildObservabilityDto> for ChildAgentObservabilitySnapshot {
    fn from(observability: SlimChildObservabilityDto) -> Self {
        Self {
            phase: observability.phase,
            blocked_reason: observability.blocked_reason,
            waiting_reason: observability.waiting_reason,
            current_work_item_id: observability.current_work_item_id,
            work_summary: observability.work_summary,
            last_progress_brief: observability.last_progress_brief,
            last_result_brief: observability.last_result_brief,
        }
    }
}
