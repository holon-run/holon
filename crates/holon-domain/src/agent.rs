use super::instructions::LoadedAgentsMdView;
use super::message::AuthorityClass;
use super::model::{AgentModelResolution, AgentModelSource, AgentModelState};
use super::operator::OperatorNotificationRecord;
use super::skills::SkillsRuntimeView;
use super::state::{
    AgentExecutionDriver, AgentState, AgentTokenUsageSummary, ClosureDecision, ClosureOutcome,
    ProviderCooldownWait, RuntimePosture, TokenUsage, WaitingReason,
};
use super::task::{ChildAgentWorkspaceMode, TaskHandle};
use super::wake::{ExternalTriggerSummary, WaitConditionSummary};
use super::workspace::{ActiveWorkspaceEntry, WorkspaceOccupancyRecord};
use crate::agent_observation::{AgentLineageChildrenSnapshot, ChildAgentObservabilitySnapshot};
use crate::agent_records::{AgentCanonicalRelationsProjection, AgentCapabilityFamily};
use crate::execution_types::{ExecutionProfile, ExecutionSnapshot};
use crate::model_values::ModelRouteRef;
use crate::model_values::ResolvedRuntimeModelPolicy;
use chrono::{DateTime, Utc};
use clap::ValueEnum;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use unicode_casefold::UnicodeCaseFold;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Default,
    Named,
    Child,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentVisibility {
    Public,
    Private,
}

impl AgentVisibility {
    pub fn label(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentOwnership {
    ParentSupervised,
    SelfOwned,
}

impl AgentOwnership {
    pub fn label(self) -> &'static str {
        match self {
            Self::ParentSupervised => "parent_supervised",
            Self::SelfOwned => "self_owned",
        }
    }

    pub fn phrase(self) -> &'static str {
        match self {
            Self::ParentSupervised => "parent-supervised",
            Self::SelfOwned => "self-owned",
        }
    }

    pub fn cleanup_summary(self) -> &'static str {
        match self {
            Self::ParentSupervised => "cleanup is owned by the parent supervision tree",
            Self::SelfOwned => "cleanup is owned by the agent's own lifecycle surface",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentProfilePreset {
    PrivateChild,
    PublicNamed,
}

pub type ToolCapabilityFamily = AgentCapabilityFamily;

impl AgentProfilePreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::PrivateChild => "private_child",
            Self::PublicNamed => "public_named",
        }
    }

    pub fn agent_tool_surface_summary(self) -> &'static str {
        match self {
            Self::PrivateChild => {
                "this profile can message authorized agents but cannot create or invoke them"
            }
            Self::PublicNamed => {
                "CreateAgent creates independent identities; SendAgentMessage sends asynchronously; InvokeAgent returns message-wait or child-result task handles"
            }
        }
    }

    pub fn allows_tool_capability_family(self, family: ToolCapabilityFamily) -> bool {
        match self {
            Self::PrivateChild => matches!(
                family,
                ToolCapabilityFamily::CoreAgent
                    | ToolCapabilityFamily::LocalEnvironment
                    | ToolCapabilityFamily::Web
                    | ToolCapabilityFamily::ExternalTrigger
            ),
            Self::PublicNamed => matches!(
                family,
                ToolCapabilityFamily::CoreAgent
                    | ToolCapabilityFamily::LocalEnvironment
                    | ToolCapabilityFamily::Web
                    | ToolCapabilityFamily::AgentCreation
                    | ToolCapabilityFamily::AuthorityExpanding
                    | ToolCapabilityFamily::ExternalTrigger
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDurability {
    Persistent,
    Ephemeral,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycleDisposition {
    #[default]
    Retain,
    DeleteOnTerminal,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentRegistryStatus {
    Active,
    Deleting,
    #[serde(alias = "archived")]
    Deleted,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentIdentityRecord {
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub kind: AgentKind,
    pub visibility: AgentVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership: Option<AgentOwnership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_preset: Option<AgentProfilePreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durability: Option<AgentDurability>,
    pub status: AgentRegistryStatus,
    #[serde(default)]
    pub revision: u64,
    /// Monotonic incarnation counter for this agent id. Deletion does not
    /// reset it: recreating a fully deleted id produces incarnation + 1 so
    /// historical evidence stays distinguishable from the new incarnation.
    #[serde(default = "default_agent_incarnation")]
    pub incarnation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage_parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_from_task_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(
        default,
        alias = "archived_at",
        skip_serializing_if = "Option::is_none"
    )]
    pub deleted_at: Option<DateTime<Utc>>,
}

fn default_agent_incarnation() -> u64 {
    1
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCreateStage {
    Reserved,
    Profiled,
    Resolved,
    Degraded,
    Bootstrapped,
    /// Bootstrap was submitted and runs in the background; poll the agent
    /// detail or the create receipt job for the terminal state.
    Provisioning,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentBootstrapStatus {
    Ready,
    Degraded,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentBootstrapStepStatus {
    Pending,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentBootstrapStep {
    pub status: AgentBootstrapStepStatus,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl AgentBootstrapStep {
    pub fn pending(now: DateTime<Utc>) -> Self {
        Self {
            status: AgentBootstrapStepStatus::Pending,
            attempts: 0,
            last_error: None,
            updated_at: now,
        }
    }

    pub fn succeeded(now: DateTime<Utc>) -> Self {
        Self {
            status: AgentBootstrapStepStatus::Succeeded,
            attempts: 0,
            last_error: None,
            updated_at: now,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentBootstrapInitialMessage {
    pub message_id: String,
    pub text: String,
    pub authority_class: AuthorityClass,
    pub creator_agent_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentBootstrapWorkspaceState {
    pub attached_workspaces: Vec<String>,
    pub execution_profile: ExecutionProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_model_override: Option<ModelRouteRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_model_override_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_model_override_service_tier: Option<crate::model_values::ServiceTier>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentBootstrapDesiredState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_driver: Option<AgentExecutionDriver>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_agent_home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<AgentBootstrapWorkspaceState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_resolution: Option<AgentModelResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_message: Option<AgentBootstrapInitialMessage>,
    /// User-initiated creation requested the default bootstrap
    /// initialization message because no explicit `initial_message` was
    /// provided. The bootstrap executor synthesizes it; legacy and repair
    /// records never set it, so reconciles of pre-existing agents cannot
    /// invent initialization turns.
    #[serde(default, skip_serializing_if = "is_default_initial_message_unset")]
    pub default_initial_message: bool,
    /// One-time hint for the language of the default bootstrap initialization
    /// reply. It is runtime-owned bootstrap metadata: it only shapes the
    /// synthesized bootstrap instruction and never becomes an agent
    /// preference, an identity field, or persisted communication guidance.
    /// Only the default (no explicit `initial_message`) creation path reads
    /// it, and it is ignored once an explicit initial message exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_response_language: Option<String>,
}

fn is_default_initial_message_unset(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentBootstrapRecord {
    pub agent_id: String,
    /// Absent only on legacy bootstrap records; never infer their generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<u64>,
    pub desired: AgentBootstrapDesiredState,
    pub template: AgentBootstrapStep,
    pub runtime: AgentBootstrapStep,
    pub workspace: AgentBootstrapStep,
    pub model: AgentBootstrapStep,
    pub initial_message: AgentBootstrapStep,
    #[serde(default)]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentBootstrapSummary {
    pub status: AgentBootstrapStatus,
    pub template: AgentBootstrapStep,
    pub runtime: AgentBootstrapStep,
    pub workspace: AgentBootstrapStep,
    pub model: AgentBootstrapStep,
    pub initial_message: AgentBootstrapStep,
}

impl AgentBootstrapRecord {
    pub fn new(agent_id: impl Into<String>, desired: AgentBootstrapDesiredState) -> Self {
        let now = Utc::now();
        Self {
            agent_id: agent_id.into(),
            incarnation: None,
            template: AgentBootstrapStep::pending(now),
            runtime: AgentBootstrapStep::pending(now),
            workspace: if desired.workspace.is_some() {
                AgentBootstrapStep::pending(now)
            } else {
                AgentBootstrapStep::succeeded(now)
            },
            model: if desired.model_resolution.is_some() {
                AgentBootstrapStep::pending(now)
            } else {
                AgentBootstrapStep::succeeded(now)
            },
            initial_message: if desired.initial_message.is_some() {
                AgentBootstrapStep::pending(now)
            } else if desired.default_initial_message {
                AgentBootstrapStep::pending(now)
            } else {
                AgentBootstrapStep::succeeded(now)
            },
            desired,
            revision: 0,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn for_incarnation(mut self, incarnation: u64) -> Self {
        self.incarnation = Some(incarnation);
        let message_id = self.initial_message_id();
        if let Some(initial) = &mut self.desired.initial_message {
            initial.message_id = message_id;
        }
        self
    }

    pub fn initial_message_id(&self) -> String {
        match self.incarnation {
            Some(incarnation) => {
                format!("agent_bootstrap_message:{}:{incarnation}", self.agent_id)
            }
            None => format!("agent_bootstrap_message:{}", self.agent_id),
        }
    }

    pub fn summary(&self) -> AgentBootstrapSummary {
        AgentBootstrapSummary {
            status: self.summary_status(),
            template: self.template.clone(),
            runtime: self.runtime.clone(),
            workspace: self.workspace.clone(),
            model: self.model.clone(),
            initial_message: self.initial_message.clone(),
        }
    }

    pub fn into_summary(self) -> AgentBootstrapSummary {
        AgentBootstrapSummary {
            status: self.summary_status(),
            template: self.template,
            runtime: self.runtime,
            workspace: self.workspace,
            model: self.model,
            initial_message: self.initial_message,
        }
    }

    fn summary_status(&self) -> AgentBootstrapStatus {
        let steps = [
            &self.template,
            &self.runtime,
            &self.workspace,
            &self.model,
            &self.initial_message,
        ];
        if steps
            .iter()
            .all(|step| step.status == AgentBootstrapStepStatus::Succeeded)
        {
            AgentBootstrapStatus::Ready
        } else {
            AgentBootstrapStatus::Degraded
        }
    }

    /// True when the frontier (first not-yet-succeeded) step never recorded
    /// a result. This identifies bootstraps interrupted before the current
    /// step was attempted; steps that already recorded a failure are left
    /// for an explicit repair instead of a startup sweep.
    pub fn frontier_step_pending(&self) -> bool {
        [
            &self.template,
            &self.runtime,
            &self.workspace,
            &self.model,
            &self.initial_message,
        ]
        .into_iter()
        .find(|step| step.status != AgentBootstrapStepStatus::Succeeded)
        .is_some_and(|step| step.status == AgentBootstrapStepStatus::Pending)
    }

    pub fn legacy_ready(agent_id: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            agent_id: agent_id.into(),
            incarnation: None,
            desired: AgentBootstrapDesiredState {
                execution_driver: None,
                acp_model: None,
                template: None,
                catalog_agent_home: None,
                workspace: None,
                model_resolution: None,
                initial_message: None,
                default_initial_message: false,
                initial_response_language: None,
            },
            template: AgentBootstrapStep::succeeded(now),
            runtime: AgentBootstrapStep::succeeded(now),
            workspace: AgentBootstrapStep::succeeded(now),
            model: AgentBootstrapStep::succeeded(now),
            initial_message: AgentBootstrapStep::succeeded(now),
            revision: 0,
            created_at: now,
            updated_at: now,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCreateReceipt {
    pub receipt_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub display_name: String,
    pub stage: AgentCreateStage,
    pub lifecycle: AgentRegistryStatus,
    pub created: bool,
    /// Background job observing the bootstrap when the receipt is returned
    /// in the `Provisioning` stage. Absent for terminal stages and for
    /// callers that bootstrap inline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub bootstrap: AgentBootstrapSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCreateResult {
    pub identity: AgentIdentityView,
    pub receipt: AgentCreateReceipt,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct CreateAgentRequest {
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_driver: Option<AgentExecutionDriver>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_message: Option<String>,
    pub authority_class: AuthorityClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_resolution: Option<AgentModelResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage_parent_agent_id: Option<String>,
    #[serde(default)]
    pub inherit_parent_runtime: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InvokeAgentTarget {
    ExistingAgent {
        agent_id: String,
        /// Zero explicitly disables the deadline, which is fixed at task creation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_timeout_ms: Option<u64>,
    },
    NewSubagent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        template: Option<String>,
        /// Optional display name, normalized by `normalize_agent_name`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default)]
        workspace_mode: ChildAgentWorkspaceMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_resolution: Option<AgentModelResolution>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct InvokeAgentRequest {
    pub target: InvokeAgentTarget,
    pub message: String,
    pub authority_class: AuthorityClass,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentInvocationReceipt {
    pub agent_id: String,
    pub created: bool,
    pub task_handle: TaskHandle,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDetail {
    pub identity: AgentIdentityView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub canonical_relations: AgentCanonicalRelationsProjection,
    /// Structured diagnosis for an identity whose canonical projection is
    /// missing (historical deletion limbo). Operators can inspect/repair it
    /// through the deletion repair entry instead of receiving a 500.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_limbo: Option<AgentHistoryLimboDiagnostic>,
    #[serde(
        default,
        skip_serializing_if = "AgentLineageChildrenSnapshot::is_empty"
    )]
    pub lineage_children: AgentLineageChildrenSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap: Option<AgentBootstrapSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion: Option<AgentDeletionJob>,
    /// Configuration-level execution driver. `None` (or omitted) keeps the
    /// native-driver interpretation for older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_driver: Option<crate::AgentExecutionDriver>,
    /// Unified driver-aware runtime model view; omitted for older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_model: Option<crate::wire::RuntimeModelView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentTreeNode {
    pub agent: AgentListEntry,
    pub canonical_relations: AgentCanonicalRelationsProjection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<AgentTreeNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentTreeProjection {
    #[serde(default)]
    pub roots: Vec<AgentTreeNode>,
}

impl AgentTreeProjection {
    pub fn into_agent_entries(self) -> Vec<AgentListEntry> {
        fn append(node: AgentTreeNode, entries: &mut Vec<AgentListEntry>) {
            entries.push(node.agent);
            for child in node.children {
                append(child, entries);
            }
        }

        let mut entries = Vec::new();
        for root in self.roots {
            append(root, &mut entries);
        }
        entries
    }
}

pub fn normalize_agent_name(value: &str) -> anyhow::Result<String> {
    let name = value.trim();
    anyhow::ensure!(!name.is_empty(), "agent name must not be empty");
    anyhow::ensure!(
        name.chars().count() <= 64,
        "agent name must be at most 64 characters"
    );
    anyhow::ensure!(
        !name.chars().any(|character| character.is_control()),
        "agent name must not contain control characters"
    );
    Ok(name.to_string())
}

pub fn agent_name_key(value: &str) -> String {
    value.case_fold().collect()
}

impl AgentIdentityRecord {
    pub fn new(
        agent_id: impl Into<String>,
        kind: AgentKind,
        visibility: AgentVisibility,
        ownership: AgentOwnership,
        profile_preset: AgentProfilePreset,
        parent_agent_id: Option<String>,
        delegated_from_task_id: Option<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            agent_id: agent_id.into(),
            name: None,
            kind,
            visibility,
            ownership: Some(ownership),
            profile_preset: Some(profile_preset),
            durability: None,
            status: AgentRegistryStatus::Active,
            revision: 0,
            incarnation: 1,
            parent_agent_id,
            lineage_parent_agent_id: None,
            delegated_from_task_id,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        }
    }

    pub fn display_name(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.agent_id.clone())
    }

    pub fn with_lineage_parent_agent_id(mut self, lineage_parent_agent_id: Option<String>) -> Self {
        self.lineage_parent_agent_id = lineage_parent_agent_id;
        self
    }

    pub fn ownership(&self) -> AgentOwnership {
        self.ownership
            .or_else(|| {
                self.durability.map(|durability| match durability {
                    AgentDurability::Persistent => AgentOwnership::SelfOwned,
                    AgentDurability::Ephemeral => AgentOwnership::ParentSupervised,
                })
            })
            .unwrap_or_else(|| {
                if self.kind == AgentKind::Child
                    || self.parent_agent_id.is_some()
                    || self.delegated_from_task_id.is_some()
                {
                    AgentOwnership::ParentSupervised
                } else {
                    AgentOwnership::SelfOwned
                }
            })
    }

    pub fn profile_preset(&self) -> AgentProfilePreset {
        self.profile_preset
            .unwrap_or_else(|| match (self.kind, self.ownership()) {
                (_, AgentOwnership::SelfOwned) => AgentProfilePreset::PublicNamed,
                _ => AgentProfilePreset::PrivateChild,
            })
    }
}

/// Content-free summary for an already authorized deletion receipt.
#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DeletionResourceCounts {
    pub pending: u64,
    pub checking: u64,
    pub removed: u64,
    pub retained: u64,
    pub resolved_elsewhere: u64,
    pub operator_required: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionStatus {
    Pending,
    Running,
    RetryableFailed,
    /// Failure that retrying cannot resolve: the persisted state needs an
    /// explicit ownership or cleanup decision from the operator.
    NeedsAttention,
    Completed,
    /// Logical force-delete succeeded, but non-provable residue (retained
    /// resources, a blocked phase, or a missing cleanup proof) still has a
    /// durable receipt. The identity is no longer admitted; cleanup can
    /// continue through explicit operator resolution or a later force delete.
    Quarantined,
    /// Terminal state reached when an operator explicitly gives up on a
    /// stopped deletion. Distinct from `NeedsAttention` (still blocked) and
    /// from `Completed` (cleanup finished).
    Abandoned,
}

impl AgentDeletionStatus {
    /// Final states that are never picked up by the deletion scheduler again.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Abandoned | Self::Quarantined)
    }
}

/// Durable evidence recorded when `--force` reaches its logical terminal state
/// while provable physical cleanup has not finished. A quarantined job keeps
/// the blocker and a content-free follow-up action so operators can continue
/// cleanup without re-creating the identity.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionQuarantineEvidence {
    /// Phase that was executing when cleanup was parked.
    pub phase: AgentDeletionPhase,
    /// Stable classification for the blocker, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<AgentDeletionFailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_input: Option<AgentDeletionRequiredInput>,
    /// Bounded explanation copied from the failed phase, never full payloads.
    pub reason: String,
    /// Whether retained resources or workload records were observed. `None`
    /// means the quarantine path did not perform a residue inspection.
    pub residue_retained: Option<bool>,
    /// Number of attempts made before quarantine.
    pub attempts: u32,
    /// Operator-facing command or action that can continue cleanup.
    pub next_action: String,
    pub quarantined_at: DateTime<Utc>,
}

/// Why a deletion job stopped in the `NeedsAttention` state.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionFailureKind {
    /// A data-condition invariant failed; another attempt cannot make progress.
    TerminalInvariant,
    /// The retry budget was exhausted while the failure stayed retryable.
    RetryBudgetExhausted,
}

/// Closed set of explicit operator inputs a stopped deletion can require.
///
/// This is a decision vocabulary, not free text: an unknown reason must fall
/// back to `Unclassified` so the control plane never parses prose.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionRequiredInput {
    /// Persisted state needs an explicit ownership/orphan resolution before
    /// cleanup can continue.
    OwnershipResolution,
    /// Cleanup cannot continue; the operator must explicitly abandon the
    /// deletion instead of retrying it. Only valid before irreversible
    /// cleanup begins.
    AbandonDecision,
    /// Cleanup stopped while still retryable; an explicit retry can continue
    /// the same deletion job.
    RetryQuarantined,
    /// Historical state needs the deletion repair/reconcile entry to reconcile
    /// evidence before cleanup can continue.
    RepairReconcile,
    /// Evidence is insufficient or conflicting; an operator must inspect and
    /// resolve the blocker manually.
    ManualIntervention,
    /// The job stopped without a classifiable required input.
    Unclassified,
}

impl AgentDeletionRequiredInput {
    pub fn for_failure_kind(kind: AgentDeletionFailureKind) -> Self {
        match kind {
            AgentDeletionFailureKind::TerminalInvariant => Self::OwnershipResolution,
            AgentDeletionFailureKind::RetryBudgetExhausted => Self::AbandonDecision,
        }
    }

    /// Required operator input for a stopped job, honoring the irreversible
    /// cleanup boundary: past that boundary an abandon decision is never a
    /// valid exit.
    pub fn for_failure_kind_and_phase(
        kind: AgentDeletionFailureKind,
        phase: AgentDeletionPhase,
    ) -> Self {
        Self::for_failure_kind_and_cleanup_state(kind, phase, false)
    }

    /// Required operator input when the runtime has observed the private
    /// history purge proof without force-delete quarantine context.
    ///
    /// Never routes a non-quarantined job to `RetryQuarantined`, which the
    /// control plane only accepts for `Quarantined` force-delete jobs.
    pub fn for_failure_kind_and_cleanup_state(
        kind: AgentDeletionFailureKind,
        phase: AgentDeletionPhase,
        private_history_cleanup_started: bool,
    ) -> Self {
        Self::for_stopped_job(
            kind,
            AgentDeletionMode::Delete,
            AgentDeletionStatus::NeedsAttention,
            phase,
            false,
            private_history_cleanup_started,
        )
    }

    /// Required operator input aligned with control-plane recovery admission.
    ///
    /// - `RetryQuarantined` is only admitted for `Quarantined` force-delete jobs.
    /// - `CleanupRepair` operates on an already-`Deleted` tombstone identity, so
    ///   neither `AbandonDecision` nor `RepairReconcile` (which transitions to
    ///   `Deleting`) is admitted; post-boundary or budget-exhausted stops
    ///   require `ManualIntervention`.
    /// - Non-force `Delete` / `ParentCleanup` jobs past the irreversible
    ///   boundary cannot be abandoned or retried via `retry-quarantined` and
    ///   point to `RepairReconcile`.
    pub fn for_stopped_job(
        kind: AgentDeletionFailureKind,
        mode: AgentDeletionMode,
        status: AgentDeletionStatus,
        phase: AgentDeletionPhase,
        force_delete: bool,
        private_history_cleanup_started: bool,
    ) -> Self {
        let irreversible_started =
            phase.is_irreversible_cleanup_started() || private_history_cleanup_started;
        if mode == AgentDeletionMode::CleanupRepair {
            return if irreversible_started {
                Self::ManualIntervention
            } else {
                match kind {
                    AgentDeletionFailureKind::TerminalInvariant => Self::OwnershipResolution,
                    AgentDeletionFailureKind::RetryBudgetExhausted => Self::ManualIntervention,
                }
            };
        }
        if irreversible_started {
            match kind {
                AgentDeletionFailureKind::RetryBudgetExhausted => {
                    if force_delete && status == AgentDeletionStatus::Quarantined {
                        Self::RetryQuarantined
                    } else {
                        Self::RepairReconcile
                    }
                }
                AgentDeletionFailureKind::TerminalInvariant => Self::RepairReconcile,
            }
        } else {
            Self::for_failure_kind(kind)
        }
    }
}

/// Operator-scoped resolution decision for a stopped deletion job.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionResolution {
    /// Explicitly give up on the deletion and return the identity to `Active`.
    Abandon,
    /// Resolve a blocked registration without touching the checkout.
    QuarantineWorktree { execution_root_id: String },
    /// Resume this job only, retaining the unowned registration.
    ResumeWorkspace {
        incarnation: u64,
        deletion_id: String,
        execution_root_id: String,
    },
    /// Explicitly isolate a conflicting root registration as a retained resource
    /// without rewriting the ambiguous row or modifying Git/disk (#5574).
    RetainConflictingRoot {
        incarnation: u64,
        deletion_id: String,
        execution_root_id: String,
    },
    /// Explicitly re-verify a stopped Workspace occupancy conflict / legacy
    /// occupancy timestamp false-positive on the original deletion job without
    /// skipping phases, inventing a worktree, or resetting the retry budget (#5597).
    ReverifyWorkspace {
        incarnation: u64,
        deletion_id: String,
    },
    /// Retry an archive phase failure on the original deletion job without
    /// changing its sealed archive destination (#5575).
    RetryArchive {
        incarnation: u64,
        deletion_id: String,
    },
    /// Explicitly resume a force-delete job parked in the terminal quarantine
    /// state. Quarantine is terminal for automatic scheduling, not for an
    /// operator-directed recovery decision.
    RetryQuarantined {
        incarnation: u64,
        deletion_id: String,
    },
    /// Explicitly migrate a paused pre-handoff Workspace deletion job from an
    /// identifiable handoff policy version (v1) to v2 after read-only preflight
    /// confirmation (#5602). Never skips Workspace and never bypasses #5597.
    MigrateHandoffPolicy {
        incarnation: u64,
        deletion_id: String,
        expected_from_policy_version: u32,
        target_policy_version: u32,
        reason: String,
        confirmation_token: String,
    },
}

/// Cleanup scope reported when an operator abandons a stopped deletion.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionAbandonCleanup {
    /// Phases that had already completed when the job stopped.
    pub completed_phases: Vec<AgentDeletionPhase>,
    /// True when the private-history purge proof is current and no residue
    /// was found at abandonment time.
    pub private_history_cleared: bool,
    /// Number of canonical lineage child records still attached at
    /// abandonment time.
    pub retained_lineage_children: u64,
    /// True when deletion phases or private-history/lineage artifacts remain.
    pub residual_artifacts: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionMode {
    #[default]
    Delete,
    CleanupRepair,
    /// Supervision-authorized deletion that must preserve accepted work.
    ParentCleanup,
}

#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionPhase {
    Fence,
    Quiesce,
    Ingress,
    Scheduler,
    Workspace,
    Archive,
    Index,
    Home,
    Finalize,
}

impl AgentDeletionPhase {
    /// All phases in execution order.
    pub const ALL: [Self; 9] = [
        Self::Fence,
        Self::Quiesce,
        Self::Ingress,
        Self::Scheduler,
        Self::Workspace,
        Self::Archive,
        Self::Index,
        Self::Home,
        Self::Finalize,
    ];

    /// The next phase in execution order, or `None` after `Finalize`.
    pub fn next(self) -> Option<Self> {
        let idx = Self::ALL.iter().position(|p| *p == self)?;
        Self::ALL.get(idx + 1).copied()
    }

    /// The Index phase purge and later phases are irreversible: an identity
    /// whose private history projection is gone must never return to Active.
    pub fn is_irreversible_cleanup_started(self) -> bool {
        self > Self::Index
    }
}

/// Durable receipt, not authority to skip a root on any other job or stop.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceResumeDecision {
    pub incarnation: u64,
    pub execution_root_id: String,
    pub stopped_at: DateTime<Utc>,
    pub decided_at: DateTime<Utc>,
    pub evidence_sha256: String,
    pub consumed_at: Option<DateTime<Utc>>,
    pub invalidated_at: Option<DateTime<Utc>>,
}

/// Content-free structured diagnostic attached when Workspace handoff stops on
/// a deterministic registration or occupancy conflict (#5574). Never embeds raw
/// `payload_json`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceConflictDiagnostic {
    pub conflict_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_execution_root_id: Option<String>,
    pub next_step: String,
}

/// Durable receipt for isolating one conflicting registration row as a retained
/// resource without rewriting the ambiguous registration or touching Git/disk
/// (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RetainedConflictRootDecision {
    pub incarnation: u64,
    pub execution_root_id: String,
    pub conflict_type: String,
    pub stopped_at: DateTime<Utc>,
    pub decided_at: DateTime<Utc>,
    pub evidence_sha256: String,
    pub consumed_at: Option<DateTime<Utc>>,
    pub invalidated_at: Option<DateTime<Utc>>,
}

/// Durable receipt for explicitly re-verifying a stopped Workspace occupancy
/// conflict / legacy `released_at` false-positive on the original deletion job
/// (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
/// live evidence digest; never skips phases or resets the general retry budget.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceReverifyDecision {
    pub incarnation: u64,
    pub stopped_at: DateTime<Utc>,
    pub decided_at: DateTime<Utc>,
    pub evidence_sha256: String,
    pub legacy_occupancy_ids: Vec<String>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub invalidated_at: Option<DateTime<Utc>>,
}

/// Durable receipt for explicitly migrating a paused pre-handoff Workspace
/// deletion job from an identifiable handoff policy version (v1) to v2 (#5602).
/// Bound strictly to the original job, incarnation, policy versions, and live
/// evidence digest from read-only preflight; never skips Workspace.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DeletionPolicyMigrationDecision {
    pub incarnation: u64,
    pub from_policy_version: u32,
    pub to_policy_version: u32,
    pub operator: String,
    pub reason: String,
    pub stopped_at: DateTime<Utc>,
    pub migrated_at: DateTime<Utc>,
    pub evidence_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidated_at: Option<DateTime<Utc>>,
}

/// Durable audit summary of an explicit handoff policy migration (#5602).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DeletionPolicyMigrationSummary {
    pub from_policy_version: u32,
    pub to_policy_version: u32,
    pub migrated_at: DateTime<Utc>,
    pub migrated_by: String,
    pub reason: String,
}

/// Structured read-only preflight result for explicit deletion handoff policy
/// migration (`policy_version 1 -> 2`) on a paused pre-handoff Workspace job
/// (#5602). Performs zero writes, wakes, or runtime loads.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DeletionPolicyMigrationPreflight {
    pub agent_id: String,
    pub deletion_id: String,
    pub incarnation: u64,
    pub identity_status: AgentRegistryStatus,
    pub job_status: AgentDeletionStatus,
    pub job_phase: AgentDeletionPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_policy_version: Option<u32>,
    pub target_policy_version: u32,
    pub handed_off: bool,
    pub eligible: bool,
    pub reason_code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeleteScopeTarget {
    pub agent_id: String,
    pub incarnation: u64,
}

/// Content-free summary of work and resources covered by a force-delete request
/// (#5575). Never copies full messages, prompts, or sensitive payloads.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeleteDispositionSummary {
    pub archive_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_path: Option<PathBuf>,
    pub pending_timers: usize,
    pub pending_timer_wakes: usize,
    pub active_waits: usize,
    pub queued_inputs: usize,
    pub pending_deliveries: usize,
    pub open_work_items: usize,
    pub unfinished_inbound_tasks: usize,
    pub had_pending_wake_hint: bool,
    #[serde(default)]
    pub external_root_ids: Vec<String>,
}

/// Durable content-free audit record for an explicit control-plane force delete
/// (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
/// removal and runtime-history GC, and queryable by `deletion_id`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentForceDeleteAudit {
    /// Original command monitor leases that must prove exit before advancing Fence.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub command_leases: std::collections::BTreeMap<String, String>,
    pub event_kind: String,
    pub deletion_id: String,
    /// Trusted control-plane principal derived strictly from control admission.
    pub control_principal: String,
    /// Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
    /// `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_caller_agent_id: Option<String>,
    pub target_agent_id: String,
    pub target_incarnation: u64,
    pub reason: String,
    pub requested_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_sleeping_until: Option<DateTime<Utc>>,
    pub cascade_supervised_children: bool,
    #[serde(default)]
    pub cascade_descendants: Vec<ForceDeleteScopeTarget>,
    pub disposition_summary: ForceDeleteDispositionSummary,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionOutcome {
    Accepted,
    Completed,
}

impl AgentDeletionOutcome {
    pub fn from_records(identity: &AgentIdentityRecord, job: &AgentDeletionJob) -> Option<Self> {
        match identity.status {
            AgentRegistryStatus::Deleting => Some(Self::Accepted),
            AgentRegistryStatus::Deleted if job.status == AgentDeletionStatus::Completed => {
                Some(Self::Completed)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeleteRecoveryDecisionSummary {
    pub decision: String,
    pub operator: String,
    pub decided_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeleteExecutionBlocker {
    pub agent_id: String,
    pub incarnation: u64,
    /// `live_execution`, `stale_projection`, or `unknown_execution`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_status: Option<String>,
    pub message: String,
    #[serde(default)]
    pub recovery_steps: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeletePendingWorkSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleeping_until: Option<DateTime<Utc>>,
    pub sleep_expired: bool,
    pub had_pending_wake_hint: bool,
    pub had_inbox_wake: bool,
    pub active_timers: usize,
    pub pending_timer_wakes: usize,
    pub active_waits: usize,
    pub queued_inputs: usize,
    pub pending_deliveries: usize,
    pub open_work_items: usize,
    pub unfinished_inbound_tasks: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeleteDescendantScope {
    pub cascade_supervised_children: bool,
    #[serde(default)]
    pub direct_supervised_children: Vec<ForceDeleteScopeTarget>,
    #[serde(default)]
    pub affected_descendants: Vec<ForceDeleteScopeTarget>,
    #[serde(default)]
    pub blocking_descendants: Vec<ForceDeleteScopeTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeleteArchiveDisposition {
    pub enabled: bool,
    pub archive_root: PathBuf,
    pub has_agent_home: bool,
    pub has_user_deliverables: bool,
    pub retry_hint: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeleteExternalResourceSummary {
    #[serde(default)]
    pub execution_root_ids: Vec<String>,
    pub dirty_worktree_policy: String,
    pub query_path: String,
}

/// Read-only preview returned by `holon agent delete <id> --force --dry-run`
/// and `DELETE /api/control/agents/{agent_id}` with `force=true, dry_run=true` (#5575).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeletePreview {
    pub agent_id: String,
    pub incarnation: u64,
    pub identity_status: AgentRegistryStatus,
    pub eligible: bool,
    pub verdict: String,
    pub reason_code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
    #[serde(default)]
    pub execution_blockers: Vec<ForceDeleteExecutionBlocker>,
    pub pending_work: ForceDeletePendingWorkSummary,
    pub descendants: ForceDeleteDescendantScope,
    pub archive: ForceDeleteArchiveDisposition,
    pub external_resources: ForceDeleteExternalResourceSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_job: Option<AgentDeletionJob>,
    #[serde(default)]
    pub next_steps: Vec<String>,
}

/// Durable deletion record view queryable by `deletion_id`, surviving AgentHome
/// removal, runtime-history GC, and same-ID reincarnation (#5575).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionRecordView {
    pub deletion_id: String,
    pub agent_id: String,
    pub incarnation: u64,
    pub status: AgentDeletionStatus,
    pub phase: AgentDeletionPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<AgentDeletionJob>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_delete_audit: Option<AgentForceDeleteAudit>,
    #[serde(default)]
    pub recovery_decisions: Vec<ForceDeleteRecoveryDecisionSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<DeletionResourceCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handed_off_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_blocker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_migration: Option<DeletionPolicyMigrationSummary>,
}

#[derive(Debug, Clone, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionJob {
    pub deletion_id: String,
    pub agent_id: String,
    #[schemars(default)]
    pub mode: AgentDeletionMode,
    pub status: AgentDeletionStatus,
    pub phase: AgentDeletionPhase,
    pub requested_by: String,
    pub expected_identity_revision: u64,
    #[schemars(default)]
    pub cascade_supervised_children: bool,
    /// Explicit user-retained export, outside the deleted AgentHome.
    pub archive_path: Option<PathBuf>,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub failure_kind: Option<AgentDeletionFailureKind>,
    /// Explicit operator input required to continue a stopped job.
    pub required_input: Option<AgentDeletionRequiredInput>,
    /// Cleanup scope recorded when an operator abandoned the job.
    pub abandon_cleanup: Option<AgentDeletionAbandonCleanup>,
    pub next_attempt_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    /// When the residue scanner last verified the private-history purge for
    /// a Completed job (or the pipeline itself completed it under the current
    /// deletion flow). Completed jobs carrying this marker are skipped by the
    /// legacy residue scan; marker-less historical Completed jobs converge by
    /// getting the marker after one verification pass.
    pub residue_verified_at: Option<DateTime<Utc>>,
    pub workspace_resume: Option<WorkspaceResumeDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_conflict: Option<WorkspaceConflictDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_conflict_resolution: Option<RetainedConflictRootDecision>,
    /// Additional audited conflict-root retention receipts when multiple
    /// conflicting registrations are isolated sequentially on the same job
    /// (#5843). Single-root jobs keep this empty for wire compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_conflict_resolutions: Vec<RetainedConflictRootDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_reverify: Option<WorkspaceReverifyDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_migration: Option<DeletionPolicyMigrationDecision>,
    /// Resource dispositions, independent of the identity's deletion status.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup_deferred: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_blockers: Vec<ForceDeleteExecutionBlocker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_delete_audit: Option<AgentForceDeleteAudit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine: Option<AgentDeletionQuarantineEvidence>,
}

#[derive(Serialize)]
struct AgentDeletionJobSer<'a> {
    deletion_id: &'a str,
    agent_id: &'a str,
    mode: AgentDeletionMode,
    status: AgentDeletionStatus,
    phase: AgentDeletionPhase,
    requested_by: &'a str,
    expected_identity_revision: u64,
    cascade_supervised_children: bool,
    /// Compatibility mirror for older clients and rollback runtimes that still
    /// require `cascade_private_children` on deletion jobs (#5183).
    cascade_private_children: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    archive_path: &'a Option<PathBuf>,
    attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_kind: &'a Option<AgentDeletionFailureKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_input: &'a Option<AgentDeletionRequiredInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    abandon_cleanup: &'a Option<AgentDeletionAbandonCleanup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_attempt_at: &'a Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completed_at: &'a Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    residue_verified_at: &'a Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_resume: &'a Option<WorkspaceResumeDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_conflict: &'a Option<WorkspaceConflictDiagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_conflict_resolution: &'a Option<RetainedConflictRootDecision>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    workspace_conflict_resolutions: &'a Vec<RetainedConflictRootDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_reverify: &'a Option<WorkspaceReverifyDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_migration: &'a Option<DeletionPolicyMigrationDecision>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cleanup_deferred: &'a Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    execution_blockers: &'a Vec<ForceDeleteExecutionBlocker>,
    #[serde(skip_serializing_if = "Option::is_none")]
    force_delete_audit: &'a Option<AgentForceDeleteAudit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quarantine: &'a Option<AgentDeletionQuarantineEvidence>,
}

#[derive(Deserialize)]
struct AgentDeletionJobDe {
    deletion_id: String,
    agent_id: String,
    #[serde(default)]
    mode: AgentDeletionMode,
    status: AgentDeletionStatus,
    phase: AgentDeletionPhase,
    requested_by: String,
    expected_identity_revision: u64,
    #[serde(default)]
    cascade_supervised_children: Option<bool>,
    #[serde(default)]
    cascade_private_children: Option<bool>,
    #[serde(default)]
    archive_path: Option<PathBuf>,
    attempts: u32,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    failure_kind: Option<AgentDeletionFailureKind>,
    #[serde(default)]
    required_input: Option<AgentDeletionRequiredInput>,
    #[serde(default)]
    abandon_cleanup: Option<AgentDeletionAbandonCleanup>,
    #[serde(default)]
    next_attempt_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    #[serde(default)]
    completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    residue_verified_at: Option<DateTime<Utc>>,
    #[serde(default)]
    workspace_resume: Option<WorkspaceResumeDecision>,
    #[serde(default)]
    workspace_conflict: Option<WorkspaceConflictDiagnostic>,
    #[serde(default)]
    workspace_conflict_resolution: Option<RetainedConflictRootDecision>,
    #[serde(default)]
    workspace_conflict_resolutions: Vec<RetainedConflictRootDecision>,
    #[serde(default)]
    workspace_reverify: Option<WorkspaceReverifyDecision>,
    #[serde(default)]
    policy_migration: Option<DeletionPolicyMigrationDecision>,
    #[serde(default)]
    cleanup_deferred: Vec<String>,
    #[serde(default)]
    execution_blockers: Vec<ForceDeleteExecutionBlocker>,
    #[serde(default)]
    force_delete_audit: Option<AgentForceDeleteAudit>,
    #[serde(default)]
    quarantine: Option<AgentDeletionQuarantineEvidence>,
}

impl Serialize for AgentDeletionJob {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        AgentDeletionJobSer {
            deletion_id: &self.deletion_id,
            agent_id: &self.agent_id,
            mode: self.mode,
            status: self.status,
            phase: self.phase,
            requested_by: &self.requested_by,
            expected_identity_revision: self.expected_identity_revision,
            cascade_supervised_children: self.cascade_supervised_children,
            cascade_private_children: self.cascade_supervised_children,
            archive_path: &self.archive_path,
            attempts: self.attempts,
            last_error: &self.last_error,
            failure_kind: &self.failure_kind,
            required_input: &self.required_input,
            abandon_cleanup: &self.abandon_cleanup,
            next_attempt_at: &self.next_attempt_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
            completed_at: &self.completed_at,
            residue_verified_at: &self.residue_verified_at,
            workspace_resume: &self.workspace_resume,
            workspace_conflict: &self.workspace_conflict,
            workspace_conflict_resolution: &self.workspace_conflict_resolution,
            workspace_conflict_resolutions: &self.workspace_conflict_resolutions,
            workspace_reverify: &self.workspace_reverify,
            policy_migration: &self.policy_migration,
            force_delete_audit: &self.force_delete_audit,
            cleanup_deferred: &self.cleanup_deferred,
            execution_blockers: &self.execution_blockers,
            quarantine: &self.quarantine,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AgentDeletionJob {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = AgentDeletionJobDe::deserialize(deserializer)?;
        let cascade_supervised_children = match (
            raw.cascade_supervised_children,
            raw.cascade_private_children,
        ) {
            (Some(supervised), Some(private)) if supervised != private => {
                return Err(serde::de::Error::custom(
                    "conflicting cascade_supervised_children and cascade_private_children values",
                ));
            }
            (Some(value), _) | (_, Some(value)) => value,
            (None, None) => false,
        };
        Ok(Self {
            deletion_id: raw.deletion_id,
            agent_id: raw.agent_id,
            mode: raw.mode,
            status: raw.status,
            phase: raw.phase,
            requested_by: raw.requested_by,
            expected_identity_revision: raw.expected_identity_revision,
            cascade_supervised_children,
            archive_path: raw.archive_path,
            attempts: raw.attempts,
            last_error: raw.last_error,
            failure_kind: raw.failure_kind,
            required_input: raw.required_input,
            abandon_cleanup: raw.abandon_cleanup,
            next_attempt_at: raw.next_attempt_at,
            created_at: raw.created_at,
            updated_at: raw.updated_at,
            completed_at: raw.completed_at,
            residue_verified_at: raw.residue_verified_at,
            workspace_resume: raw.workspace_resume,
            workspace_conflict: raw.workspace_conflict,
            workspace_conflict_resolution: raw.workspace_conflict_resolution,
            workspace_conflict_resolutions: raw.workspace_conflict_resolutions,
            workspace_reverify: raw.workspace_reverify,
            policy_migration: raw.policy_migration,
            force_delete_audit: raw.force_delete_audit,
            cleanup_deferred: raw.cleanup_deferred,
            execution_blockers: raw.execution_blockers,
            quarantine: raw.quarantine,
        })
    }
}

impl AgentDeletionJob {
    /// All recorded conflict-root retention decisions (primary single-root slot
    /// plus any sequential multi-root decisions).
    pub fn workspace_conflict_resolutions_iter(
        &self,
    ) -> impl Iterator<Item = &RetainedConflictRootDecision> {
        self.workspace_conflict_resolution
            .iter()
            .chain(self.workspace_conflict_resolutions.iter())
    }

    /// Record one approved conflict-root retention receipt while preserving the
    /// single-root `workspace_conflict_resolution` slot for compatibility.
    pub fn record_workspace_conflict_resolution(&mut self, decision: RetainedConflictRootDecision) {
        if self.workspace_conflict_resolution.is_none()
            || (self.workspace_conflict_resolutions.is_empty()
                && self
                    .workspace_conflict_resolution
                    .as_ref()
                    .is_some_and(|existing| {
                        existing.invalidated_at.is_some()
                            || existing.execution_root_id == decision.execution_root_id
                    }))
        {
            self.workspace_conflict_resolution = Some(decision);
            return;
        }
        if let Some(existing) = self.workspace_conflict_resolution.as_mut() {
            if existing.execution_root_id == decision.execution_root_id {
                *existing = decision;
                return;
            }
        }
        if let Some(existing) = self
            .workspace_conflict_resolutions
            .iter_mut()
            .find(|r| r.execution_root_id == decision.execution_root_id)
        {
            *existing = decision;
        } else {
            self.workspace_conflict_resolutions.push(decision);
        }
    }

    /// Mark every active unconsumed conflict-root retention receipt as consumed.
    pub fn mark_unconsumed_conflict_resolutions_consumed(&mut self, now: DateTime<Utc>) {
        if let Some(receipt) = &mut self.workspace_conflict_resolution {
            if receipt.consumed_at.is_none() && receipt.invalidated_at.is_none() {
                receipt.consumed_at = Some(now);
            }
        }
        for receipt in &mut self.workspace_conflict_resolutions {
            if receipt.consumed_at.is_none() && receipt.invalidated_at.is_none() {
                receipt.consumed_at = Some(now);
            }
        }
    }

    /// Invalidate every active unconsumed conflict-root retention receipt.
    pub fn invalidate_unconsumed_conflict_resolutions(&mut self, now: DateTime<Utc>) {
        if let Some(receipt) = &mut self.workspace_conflict_resolution {
            if receipt.consumed_at.is_none() && receipt.invalidated_at.is_none() {
                receipt.invalidated_at = Some(now);
            }
        }
        for receipt in &mut self.workspace_conflict_resolutions {
            if receipt.consumed_at.is_none() && receipt.invalidated_at.is_none() {
                receipt.invalidated_at = Some(now);
            }
        }
    }

    /// Park this job for operator attention: stop automatic `due`
    /// scheduling, keep the diagnostic message, and record the required
    /// operator input. Single source shared by the settle path and the
    /// metadata-pending budget park (#4711). A parked job is never
    /// misreported as `Completed`.
    pub fn park_for_attention(
        &mut self,
        kind: AgentDeletionFailureKind,
        message: String,
        now: DateTime<Utc>,
    ) {
        self.park_for_attention_with_cleanup_state(kind, message, now, false);
    }

    /// Park this job using the runtime's private-history cleanup boundary.
    pub fn park_for_attention_with_cleanup_state(
        &mut self,
        kind: AgentDeletionFailureKind,
        message: String,
        now: DateTime<Utc>,
        private_history_cleanup_started: bool,
    ) {
        self.status = AgentDeletionStatus::NeedsAttention;
        self.failure_kind = Some(kind);
        self.required_input = Some(AgentDeletionRequiredInput::for_stopped_job(
            kind,
            self.mode,
            AgentDeletionStatus::NeedsAttention,
            self.phase,
            self.force_delete_audit.is_some(),
            private_history_cleanup_started,
        ));
        self.last_error = Some(message);
        self.updated_at = now;
        self.next_attempt_at = None;
    }

    /// Logical terminal state for `--force` (#5639): the identity is no longer
    /// admitted and no automatic retry is scheduled, while the blocker and
    /// evidence stay durable so physical cleanup can continue later. Force
    /// success never requires provable physical residue cleanup.
    pub fn quarantine_force_delete(
        &mut self,
        kind: AgentDeletionFailureKind,
        message: String,
        now: DateTime<Utc>,
        residue_retained: Option<bool>,
    ) {
        self.quarantine_force_delete_with_cleanup_state(
            kind,
            message,
            now,
            residue_retained,
            false,
        );
    }

    /// Quarantine this job using the runtime's private-history cleanup
    /// boundary. `purge_started` is irreversible even while the phase remains
    /// `Index`.
    pub fn quarantine_force_delete_with_cleanup_state(
        &mut self,
        kind: AgentDeletionFailureKind,
        message: String,
        now: DateTime<Utc>,
        residue_retained: Option<bool>,
        private_history_cleanup_started: bool,
    ) {
        let required_input = AgentDeletionRequiredInput::for_stopped_job(
            kind,
            self.mode,
            AgentDeletionStatus::Quarantined,
            self.phase,
            true,
            private_history_cleanup_started,
        );
        let irreversible_started = self.phase.is_irreversible_cleanup_started()
            || private_history_cleanup_started
            || self
                .quarantine
                .as_ref()
                .is_some_and(|evidence| evidence.phase.is_irreversible_cleanup_started());
        self.status = AgentDeletionStatus::Quarantined;
        self.failure_kind = Some(kind);
        self.required_input = Some(required_input);
        self.last_error = Some(message.clone());
        self.updated_at = now;
        self.next_attempt_at = None;
        let expected_incarnation = self
            .force_delete_audit
            .as_ref()
            .map(|audit| audit.target_incarnation)
            .unwrap_or(self.expected_identity_revision);
        let next_action = if let Some(conflict) = &self.workspace_conflict {
            format!(
                "{}; or inspect with `holon agent status {}`",
                conflict.next_step, self.agent_id
            )
        } else if irreversible_started {
            format!(
                "retry quarantined cleanup with `holon agent delete {} --resolve retry-quarantined --expected-incarnation {} --deletion-id {}`; if evidence is insufficient inspect `holon agent deletion repair {}` (never abandon after irreversible cleanup)",
                self.agent_id, expected_incarnation, self.deletion_id, self.agent_id
            )
        } else {
            format!(
                "retry quarantined deletion with `holon agent delete {} --resolve retry-quarantined --expected-incarnation {} --deletion-id {}` or abandon with `holon agent delete {} --resolve abandon --expected-incarnation {} --deletion-id {}`; inspect with `holon agent status {}`",
                self.agent_id,
                expected_incarnation,
                self.deletion_id,
                self.agent_id,
                expected_incarnation,
                self.deletion_id,
                self.agent_id
            )
        };
        self.quarantine = Some(AgentDeletionQuarantineEvidence {
            phase: self.phase,
            failure_kind: Some(kind),
            required_input: Some(required_input),
            reason: message,
            residue_retained,
            attempts: self.attempts,
            next_action,
            quarantined_at: now,
        });
    }
}

/// Closed verdict vocabulary for historical deletion limbo / repair diagnostics.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionRepairVerdict {
    RepairRequired,
    ManualIntervention,
    BlockedWorkspaceHandoff,
}

/// Closed next-action vocabulary; never emits a rejected `abandon`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeletionRepairNextAction {
    RepairReconcile,
    FinishDeletedCleanup,
    InspectOnly,
    RetryQuarantined,
    ManualIntervention,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentHistoryLimboState {
    HistoryLimbo,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentHistoryLimboInvariants {
    pub never_restore_active: bool,
    pub workspace_handoff_guarded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionRepairBeforeAfter {
    pub identity_status: AgentRegistryStatus,
    pub projection_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_status: Option<AgentDeletionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_phase: Option<AgentDeletionPhase>,
}

/// Read-only diagnosis for an identity with a missing canonical projection or
/// a stopped deletion job eligible for reconcile.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentHistoryLimboDiagnostic {
    /// All local projections cleared for the sealed ID, across observers and incarnations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_id_cleanup: Option<SealedIdCleanup>,
    /// Historical job metadata accepted as legacy residue for a sealed-ID
    /// cleanup. Only present when the finished job still carries
    /// `completed_at` / stale `required_input`. These fields are metadata,
    /// never cleanup proof, and must deserialize to the same list on replay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_job_metadata: Vec<String>,
    pub state: AgentHistoryLimboState,
    pub agent_id: String,
    pub identity_status: AgentRegistryStatus,
    pub expected_incarnation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_status: Option<AgentDeletionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_phase: Option<AgentDeletionPhase>,
    pub identity_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_revision: Option<u64>,
    pub evidence_revision: u64,
    pub projection_status: String,
    pub canonical_relations_status: String,
    pub runtime_presence: String,
    pub deletion_job: String,
    pub safe_to_delete: bool,
    pub safe_to_repair: bool,
    pub irreversible_cleanup_started: bool,
    pub verdict: AgentDeletionRepairVerdict,
    pub next_action: AgentDeletionRepairNextAction,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_evidence: Vec<String>,
    pub invariants: AgentHistoryLimboInvariants,
    pub before: AgentDeletionRepairBeforeAfter,
    pub after: AgentDeletionRepairBeforeAfter,
    pub evidence_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
}

/// Request to inspect (dry-run) or apply the deletion repair/reconcile entry.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionRepairRequest {
    pub expected_incarnation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_id: Option<String>,
    pub observed_phase: AgentDeletionPhase,
    pub identity_revision: u64,
    pub job_revision: u64,
    pub evidence_revision: u64,
    pub evidence_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
    #[serde(default)]
    pub apply: bool,
}

/// Result of dry-run or applied deletion repair/reconcile.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionRepairResponse {
    pub applied: bool,
    pub dry_run: bool,
    pub idempotent: bool,
    pub agent_id: String,
    pub diagnostic: AgentHistoryLimboDiagnostic,
    pub before: AgentDeletionRepairBeforeAfter,
    pub after: AgentDeletionRepairBeforeAfter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_id: Option<String>,
}

/// Audit record for each dry-run/apply repair evaluation. It intentionally
/// excludes private history bodies, message content and credentials.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionRepairAudit {
    pub audit_id: String,
    pub agent_id: String,
    pub operator: String,
    pub scope: String,
    pub evidence_hash: String,
    pub verdict: AgentDeletionRepairVerdict,
    pub before: AgentDeletionRepairBeforeAfter,
    pub after: AgentDeletionRepairBeforeAfter,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<String>,
    pub result: String,
    pub created_at: DateTime<Utc>,
    /// Stored idempotency snapshot so an exact replay can return the original
    /// response without partial writes or re-derived evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_response: Option<Box<AgentDeletionRepairResponse>>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SealedIdCleanup {
    pub read_cursors: u64,
    pub index_cursors: u64,
    pub notifications: u64,
    pub inbox_records: u64,
    pub inbox_causes: u64,
    /// Target-scoped (`audit_events.agent_id = <agent_id>`) `deletion_quiesce`
    /// rows across incarnations queued for permanent deletion (#6047).
    #[serde(default)]
    pub deletion_quiesce_audits: u64,
    /// Target-scoped (`audit_events.agent_id = <agent_id>`) `agent_recreated`
    /// rows across incarnations queued for permanent deletion (#6047).
    #[serde(default)]
    pub agent_recreated_audits: u64,
    /// True when one or more target-scoped lifecycle `audit_events` rows will
    /// be permanently deleted without payload archival.
    #[serde(default)]
    pub irreversible_audit_erasure: bool,
    /// Explicit warning when target-scoped lifecycle `audit_events` rows will
    /// be permanently erased; only the sanitized host-scoped summary survives commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_erasure_notice: Option<String>,
    /// Passive `agent_states` rows (`status = stopped`, no active execution,
    /// wake, or unarchived worktree binding) queued for permanent deletion (#6083).
    #[serde(default)]
    pub agent_states: u64,
    /// `agent_bootstraps` rows queued for permanent deletion (#6083).
    #[serde(default)]
    pub agent_bootstraps: u64,
    /// `agent_capability_policy_rules` rows across revisions queued for
    /// permanent deletion (#6083).
    #[serde(default)]
    pub agent_capability_policy_rules: u64,
    /// `agent_capability_policy_records` rows across revisions queued for
    /// permanent deletion (#6083).
    #[serde(default)]
    pub agent_capability_policy_records: u64,
    /// `agent_message_policy_rules` rows across revisions queued for
    /// permanent deletion (#6083).
    #[serde(default)]
    pub agent_message_policy_rules: u64,
    /// `agent_message_policy_records` rows across revisions queued for
    /// permanent deletion (#6083).
    #[serde(default)]
    pub agent_message_policy_records: u64,
    /// `agent_durability_records` rows across revisions queued for
    /// permanent deletion (#6083).
    #[serde(default)]
    pub agent_durability_records: u64,
    /// `agent_lifecycle_attachment_records` rows across revisions queued for
    /// permanent deletion (#6083).
    #[serde(default)]
    pub agent_lifecycle_attachment_records: u64,
    /// True when one or more passive canonical state/policy rows will be
    /// permanently deleted without payload archival (#6083).
    #[serde(default)]
    pub irreversible_state_and_policy_erasure: bool,
    /// Explicit warning when passive canonical state/policy rows will be
    /// permanently erased; only the sanitized host-scoped summary survives commit (#6083).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_and_policy_erasure_notice: Option<String>,
}

/// Read-only preflight classification for explicit safe cleanup of an ephemeral
/// supervision-attached child identity (#5526).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCleanupPreflightVerdict {
    /// Eligible for safe cleanup; no deletion job exists yet.
    Eligible,
    /// A durable deletion job already exists for this target and incarnation.
    ExistingJob,
    /// Target is not an eligible private ephemeral supervision-attached child
    /// (or does not exist / is forbidden such as self or the default agent).
    NotApplicable,
    /// Independent cross-table evidence is missing or conflicting; retain target.
    InsufficientEvidence,
    /// Active execution, work, descendant, artifact, or user-deliverable blocker.
    Blocked,
    /// Requested incarnation does not match current incarnation (or was already deleted).
    StaleIncarnation,
}

/// Structured read-only preflight outcome shared by `DeleteAgent(dry_run=true)`
/// and the control-plane safe cleanup preflight endpoint (#5526).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCleanupPreflight {
    pub agent_id: String,
    pub expected_incarnation: u64,
    pub verdict: AgentCleanupPreflightVerdict,
    pub safe_to_submit: bool,
    pub reason_code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmet_conditions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_job: Option<AgentDeletionJob>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<DeletionResourceCounts>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentIdentityView {
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip, default = "default_agent_kind")]
    #[schemars(skip)]
    pub kind: AgentKind,
    #[serde(skip, default = "default_agent_visibility")]
    #[schemars(skip)]
    pub visibility: AgentVisibility,
    #[serde(skip, default = "default_agent_ownership")]
    #[schemars(skip)]
    pub ownership: AgentOwnership,
    #[serde(skip, default = "default_agent_profile_preset")]
    #[schemars(skip)]
    pub profile_preset: AgentProfilePreset,
    /// True for an active Agent. The rename endpoint still checks control authorization.
    #[serde(default)]
    pub can_rename: bool,
    pub status: AgentRegistryStatus,
    pub is_default_agent: bool,
    /// Monotonic incarnation counter; 1 for the original identity and +1
    /// for every explicit recreation of the same agent id after a fully
    /// completed deletion.
    #[serde(default = "default_agent_incarnation")]
    pub incarnation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage_parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_from_task_id: Option<String>,
}

fn default_agent_kind() -> AgentKind {
    AgentKind::Named
}

fn default_agent_visibility() -> AgentVisibility {
    AgentVisibility::Public
}

fn default_agent_ownership() -> AgentOwnership {
    AgentOwnership::SelfOwned
}

fn default_agent_profile_preset() -> AgentProfilePreset {
    AgentProfilePreset::PublicNamed
}

impl AgentIdentityView {
    /// Consume an already-owned identity without duplicating its text fields.
    pub fn from_owned_record(record: AgentIdentityRecord, default_agent_id: &str) -> Self {
        let ownership = record.ownership();
        let profile_preset = record.profile_preset();
        let is_default_agent = record.agent_id == default_agent_id;
        Self {
            agent_id: record.agent_id,
            name: record.name,
            kind: record.kind,
            visibility: record.visibility,
            ownership,
            profile_preset,
            can_rename: record.status == AgentRegistryStatus::Active,
            status: record.status,
            is_default_agent,
            incarnation: record.incarnation,
            parent_agent_id: record.parent_agent_id,
            lineage_parent_agent_id: record.lineage_parent_agent_id,
            delegated_from_task_id: record.delegated_from_task_id,
        }
    }

    pub fn from_record(record: &AgentIdentityRecord, default_agent_id: &str) -> Self {
        Self {
            agent_id: record.agent_id.clone(),
            name: record.name.clone(),
            kind: record.kind,
            visibility: record.visibility,
            ownership: record.ownership(),
            profile_preset: record.profile_preset(),
            can_rename: record.status == AgentRegistryStatus::Active,
            status: record.status,
            is_default_agent: record.agent_id == default_agent_id,
            incarnation: record.incarnation,
            parent_agent_id: record.parent_agent_id.clone(),
            lineage_parent_agent_id: record.lineage_parent_agent_id.clone(),
            delegated_from_task_id: record.delegated_from_task_id.clone(),
        }
    }

    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.agent_id)
    }

    pub fn relation_summary(&self) -> String {
        if let Some(parent_agent_id) = self.lineage_parent_agent_id.as_deref() {
            format!("agent with lineage parent `{parent_agent_id}`")
        } else {
            "independently addressable agent identity".into()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChildAgentSummary {
    pub identity: AgentIdentityView,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_run_id: Option<String>,
    pub pending: usize,
    pub active_task_count: usize,
    pub observability: ChildAgentObservabilitySnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Booting,
    AwakeIdle,
    AwakeRunning,
    AwaitingTask,
    Asleep,
    #[serde(alias = "paused")]
    Stopped,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentSchedulingPosture {
    Unknown,
    #[serde(alias = "archived")]
    Stopped,
    ActiveTurn,
    HasQueuedInput,
    HasRunnableWork,
    WaitingForTask,
    WaitingForExternal,
    WaitingForOperator,
    Blocked,
    Idle,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentPostureProjection {
    pub posture: AgentSchedulingPosture,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

impl Default for AgentPostureProjection {
    fn default() -> Self {
        Self {
            posture: AgentSchedulingPosture::Unknown,
            reason: "posture projection unavailable".into(),
            work_item_id: None,
            task_id: None,
            run_id: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Start,
    Stop,
}

impl ControlAction {
    pub fn canonical(&self) -> Self {
        self.clone()
    }

    pub fn is_start(&self) -> bool {
        matches!(self, Self::Start)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentLifecycleHint {
    pub accepts_external_messages: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_hint: Option<String>,
}

impl Default for AgentLifecycleHint {
    fn default() -> Self {
        Self {
            accepts_external_messages: true,
            operator_hint: None,
        }
    }
}

impl AgentLifecycleHint {
    pub const STOPPED_OPERATOR_HINT: &str =
        "agent is administratively stopped; start before new prompts or wakes";
    pub const DELETING_OPERATOR_HINT: &str =
        "agent deletion is in progress; inspect deletion status to resolve blockers";

    #[allow(unused_variables)]
    pub fn from_status(agent_id: &str, status: AgentStatus) -> Self {
        if status == AgentStatus::Stopped {
            return Self {
                accepts_external_messages: false,
                operator_hint: Some(Self::STOPPED_OPERATOR_HINT.into()),
            };
        }
        Self::default()
    }

    pub fn from_identity_and_status(
        agent_id: &str,
        identity_status: AgentRegistryStatus,
        status: AgentStatus,
    ) -> Self {
        match identity_status {
            AgentRegistryStatus::Deleting => Self {
                accepts_external_messages: false,
                operator_hint: Some(Self::DELETING_OPERATOR_HINT.into()),
            },
            AgentRegistryStatus::Deleted => Self {
                accepts_external_messages: false,
                operator_hint: None,
            },
            AgentRegistryStatus::Active => Self::from_status(agent_id, status),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentSummary {
    pub identity: AgentIdentityView,
    pub agent: AgentState,
    #[serde(default)]
    pub scheduling_posture: AgentPostureProjection,
    #[serde(default)]
    pub active_task_count: usize,
    #[serde(default)]
    pub lifecycle: AgentLifecycleHint,
    pub model: AgentModelState,
    pub token_usage: AgentTokenUsageSummary,
    pub closure: ClosureDecision,
    pub execution: ExecutionSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_workspace_occupancy: Option<WorkspaceOccupancyRecord>,
    pub loaded_agents_md: LoadedAgentsMdView,
    pub skills: SkillsRuntimeView,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_children: Vec<ChildAgentSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_wait_conditions: Vec<WaitConditionSummary>,
    #[serde(default)]
    pub active_external_triggers: Vec<ExternalTriggerSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_operator_notifications: Vec<OperatorNotificationRecord>,
    pub recent_brief_count: usize,
    pub recent_event_count: usize,
    /// Active turn-local provider cooldown wait sub-state, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_cooldown_wait: Option<ProviderCooldownWait>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentListModelSummary {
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

impl From<&AgentModelState> for AgentListModelSummary {
    fn from(value: &AgentModelState) -> Self {
        Self {
            source: value.source.clone(),
            runtime_default_model: value.runtime_default_model.clone(),
            effective_model: value.effective_model.clone(),
            requested_model: value.requested_model.clone(),
            active_model: value.active_model.clone(),
            fallback_active: value.fallback_active,
            effective_fallback_models: value.effective_fallback_models.clone(),
            override_model: value.override_model.clone(),
            override_reasoning_effort: value.override_reasoning_effort.clone(),
            override_service_tier: value.override_service_tier,
            effective_service_tier: value.effective_service_tier,
        }
    }
}

impl From<AgentModelState> for AgentListModelSummary {
    fn from(value: AgentModelState) -> Self {
        Self {
            source: value.source,
            runtime_default_model: value.runtime_default_model,
            effective_model: value.effective_model,
            requested_model: value.requested_model,
            active_model: value.active_model,
            fallback_active: value.fallback_active,
            effective_fallback_models: value.effective_fallback_models,
            override_model: value.override_model,
            override_reasoning_effort: value.override_reasoning_effort,
            override_service_tier: value.override_service_tier,
            effective_service_tier: value.effective_service_tier,
        }
    }
}

impl AgentListModelSummary {
    pub fn into_model_state(self) -> AgentModelState {
        AgentModelState {
            source: self.source,
            runtime_default_model: self.runtime_default_model,
            effective_model: self.effective_model,
            requested_model: self.requested_model,
            active_model: self.active_model,
            fallback_active: self.fallback_active,
            effective_fallback_models: self.effective_fallback_models,
            override_model: self.override_model,
            override_reasoning_effort: self.override_reasoning_effort,
            override_service_tier: self.override_service_tier,
            effective_service_tier: self.effective_service_tier,
            override_unresolved: false,
            resolved_policy: ResolvedRuntimeModelPolicy::default(),
        }
    }
}

/// The version and availability of a last complete Agent publication observation.
/// These values describe an observation; they never authorize execution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentListObservation {
    pub identity_revision: u64,
    pub owner_epoch: u64,
    pub publication_generation: u64,
    pub status: AgentListObservationStatus,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentListObservationStatus {
    Current,
    Committing,
    ReconciliationPending,
    RepairPending,
    OwnerPending,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentListWorkspaceEntry {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_alias: Option<String>,
    pub workspace_anchor: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
}

impl From<crate::WorkspaceEntry> for AgentListWorkspaceEntry {
    fn from(entry: crate::WorkspaceEntry) -> Self {
        Self {
            workspace_id: entry.workspace_id,
            workspace_alias: entry.workspace_alias,
            workspace_anchor: entry.workspace_anchor,
            workspace_kind: entry.workspace_kind,
            repo_name: entry.repo_name,
        }
    }
}

impl From<&crate::WorkspaceEntry> for AgentListWorkspaceEntry {
    fn from(entry: &crate::WorkspaceEntry) -> Self {
        Self {
            workspace_id: entry.workspace_id.clone(),
            workspace_alias: entry.workspace_alias.clone(),
            workspace_anchor: entry.workspace_anchor.clone(),
            workspace_kind: entry.workspace_kind.clone(),
            repo_name: entry.repo_name.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentListEntry {
    #[serde(flatten)]
    pub roster: AgentRosterMembership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<AgentListObservation>,
    pub identity: AgentIdentityView,
    pub status: AgentStatus,
    #[serde(default)]
    pub scheduling_posture: AgentPostureProjection,
    #[serde(default)]
    pub lifecycle: AgentLifecycleHint,
    #[serde(default)]
    pub pending: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<WaitingReason>,
    pub model: AgentListModelSummary,
    /// Configuration-level execution driver; omitted for older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_driver: Option<crate::AgentExecutionDriver>,
    /// Unified driver-aware runtime model view; omitted for older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_model: Option<crate::wire::RuntimeModelView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_workspace_entry: Option<ActiveWorkspaceEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_workspaces: Vec<AgentListWorkspaceEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentRosterMembership {
    #[serde(default)]
    pub lifecycle_attachment: crate::AgentLifecycleAttachment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_supervisor_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_supervisor_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_attention: Option<OperatorAttentionProjection>,
    #[serde(default)]
    pub folded_subagent_count: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperatorAttentionKind {
    WaitingForOperator,
    Blocked,
    CleanupRequired,
    DeletionNeedsAttention,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct OperatorAttentionProjection {
    pub kind: OperatorAttentionKind,
    pub reason: String,
    pub since: DateTime<Utc>,
}

impl AgentListEntry {
    pub fn from_summary(summary: &AgentSummary) -> Self {
        let model: AgentListModelSummary = (&summary.model).into();
        let slim_model = crate::wire::SlimAgentModelDto::from(&model);
        let runtime_model = Some(crate::wire::RuntimeModelView::for_driver(
            &summary.agent.execution_driver,
            &slim_model,
            summary.agent.acp_model.as_deref(),
        ));
        Self {
            roster: AgentRosterMembership::default(),
            observation: None,
            identity: summary.identity.clone(),
            status: summary.agent.status.clone(),
            scheduling_posture: summary.scheduling_posture.clone(),
            lifecycle: summary.lifecycle.clone(),
            pending: summary.agent.pending,
            current_run_id: summary.agent.current_run_id.clone(),
            waiting_reason: summary.closure.waiting_reason,
            model,
            execution_driver: Some(summary.agent.execution_driver.clone()),
            runtime_model,
            active_workspace_entry: summary
                .agent
                .active_workspace_entry
                .clone()
                .map(ActiveWorkspaceEntry::without_projection_metadata),
            attached_workspaces: Vec::new(),
        }
    }

    pub fn into_agent_summary_placeholder(self) -> AgentSummary {
        let mut agent = AgentState::new(self.identity.agent_id.clone());
        agent.status = self.status;
        agent.pending = self.pending;
        agent.current_run_id = self.current_run_id;
        if let Some(driver) = self.execution_driver {
            agent.execution_driver = driver;
        }
        if let Some(acp_model) = self.runtime_model.and_then(|view| view.acp) {
            agent.acp_model = Some(Box::new(acp_model));
        }
        agent.active_workspace_entry = self.active_workspace_entry.clone();
        agent.attached_workspaces = self
            .attached_workspaces
            .iter()
            .map(|entry| entry.workspace_id.clone())
            .collect();
        agent.model_override = self.model.override_model.clone();
        agent.model_override_reasoning_effort = self.model.override_reasoning_effort.clone();

        let runtime_posture = if agent.status == AgentStatus::Asleep {
            RuntimePosture::Sleeping
        } else {
            RuntimePosture::Awake
        };
        let closure = ClosureDecision {
            outcome: if self.waiting_reason.is_some() {
                ClosureOutcome::Waiting
            } else {
                ClosureOutcome::Completed
            },
            waiting_reason: self.waiting_reason,
            work_signal: None,
            runtime_posture,
            evidence: Vec::new(),
        };
        let execution = if let Some(entry) = agent.active_workspace_entry.as_ref() {
            ExecutionSnapshot {
                profile: ExecutionProfile::default(),
                policy: ExecutionProfile::default().policy_snapshot(),
                attached_workspaces: Vec::new(),
                workspace_id: Some(entry.workspace_id.clone()),
                workspace_anchor: entry.workspace_anchor.clone(),
                execution_root: entry.execution_root.clone(),
                cwd: entry.cwd.clone(),
                execution_root_id: Some(entry.execution_root_id.clone()),
                projection_kind: Some(entry.projection_kind),
                access_mode: Some(entry.access_mode),
                worktree_root: None,
                execution_roots: Vec::new(),
            }
        } else {
            ExecutionSnapshot {
                profile: ExecutionProfile::default(),
                policy: ExecutionProfile::default().policy_snapshot(),
                attached_workspaces: Vec::new(),
                workspace_id: None,
                workspace_anchor: PathBuf::new(),
                execution_root: PathBuf::new(),
                cwd: PathBuf::new(),
                execution_root_id: None,
                projection_kind: None,
                access_mode: None,
                worktree_root: None,
                execution_roots: Vec::new(),
            }
        };

        AgentSummary {
            identity: self.identity,
            lifecycle: self.lifecycle,
            scheduling_posture: self.scheduling_posture,
            model: self.model.into_model_state(),
            token_usage: AgentTokenUsageSummary {
                total: TokenUsage::new(0, 0),
                total_model_rounds: 0,
                last_turn: None,
            },
            closure,
            execution,
            agent,
            active_task_count: 0,
            active_workspace_occupancy: None,
            loaded_agents_md: LoadedAgentsMdView::default(),
            skills: SkillsRuntimeView::default(),
            active_children: Vec::new(),
            active_wait_conditions: Vec::new(),
            active_external_triggers: Vec::new(),
            recent_operator_notifications: Vec::new(),
            recent_brief_count: 0,
            recent_event_count: 0,
            provider_cooldown_wait: None,
        }
    }
}

#[cfg(test)]
mod deletion_job_compat_tests;
