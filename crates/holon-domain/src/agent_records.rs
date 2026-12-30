use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageOrigin, Priority,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentIdentityLifecycle {
    Active,
    Deleting,
    Deleted,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycleFenceState {
    Open,
    DeletionFenced,
    Tombstoned,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentLineageCreationCause {
    LegacySpawn,
    CreateAgent,
    Migration,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentLineageRecord {
    pub child_agent_id: String,
    pub parent_agent_id: String,
    pub creation_cause: AgentLineageCreationCause,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentSupervisionState {
    Active,
    CleanupRequired,
    Closed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentSupervisionCloseReason {
    Deleted,
    Promoted,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentSupervisionRecord {
    pub supervision_id: String,
    pub supervisor_agent_id: String,
    pub child_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_from_work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_from_task_id: Option<String>,
    pub state: AgentSupervisionState,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_incarnation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_incarnation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<AgentSupervisionCloseReason>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCanonicalDurability {
    Persistent,
    Ephemeral,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDurabilityRecord {
    pub agent_id: String,
    pub durability: AgentCanonicalDurability,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycleAttachment {
    #[default]
    Independent,
    SupervisionAttached,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentLifecycleAttachmentRecord {
    pub agent_id: String,
    pub attachment: AgentLifecycleAttachment,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCapabilityFamily {
    CoreAgent,
    LocalEnvironment,
    Web,
    AgentCreation,
    AuthorityExpanding,
    ExternalTrigger,
}

impl AgentCapabilityFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::CoreAgent => "core_agent",
            Self::LocalEnvironment => "local_environment",
            Self::Web => "web",
            Self::AgentCreation => "agent_creation",
            Self::AuthorityExpanding => "authority_expanding",
            Self::ExternalTrigger => "external_trigger",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentPolicyEffect {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCapabilityPolicyRule {
    pub family: AgentCapabilityFamily,
    pub effect: AgentPolicyEffect,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCapabilityPolicyRecord {
    pub agent_id: String,
    pub revision: u64,
    pub rules: Vec<AgentCapabilityPolicyRule>,
    pub created_at: DateTime<Utc>,
}

impl AgentCapabilityPolicyRecord {
    pub fn allows(&self, family: AgentCapabilityFamily) -> bool {
        self.rules
            .iter()
            .rev()
            .find(|rule| rule.family == family)
            .is_some_and(|rule| rule.effect == AgentPolicyEffect::Allow)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessagePrincipalKind {
    Operator,
    SupervisingParent,
    PeerAgent,
    ExternalIngress,
    RuntimeCapability,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentMessagePolicyRule {
    pub principal_kind: AgentMessagePrincipalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    pub effect: AgentPolicyEffect,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentMessagePolicyRecord {
    pub agent_id: String,
    pub revision: u64,
    pub default_effect: AgentPolicyEffect,
    pub rules: Vec<AgentMessagePolicyRule>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageDeliveryOutcome {
    Accepted,
    Rejected,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageDeliveryState {
    Queued,
    Dispatched,
    Consumed,
    Failed,
    CancelledByDeletion,
    Rejected,
}

impl AgentMessageDeliveryState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Consumed | Self::Failed | Self::CancelledByDeletion | Self::Rejected
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageDeliveryRejectionCode {
    TargetNotFound,
    MessageNotAuthorized,
    InvalidMessage,
    InvalidCorrelation,
    InvalidPriority,
    IdempotencyConflict,
    AgentStopped,
    AgentDeleting,
    AgentDeleted,
    QueueUnavailable,
    // The shared delivery budget of the message chain is exhausted.
    MessageChainBudgetExhausted,
}

impl AgentMessageDeliveryRejectionCode {
    pub fn retryable(self) -> bool {
        matches!(self, Self::AgentStopped | Self::QueueUnavailable)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentMessageSendRequest {
    pub target_agent_id: String,
    pub content: MessageBody,
    pub client_idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_priority: Option<Priority>,
    #[serde(default)]
    pub forward: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_context_id: Option<String>,
}

/// Trusted runtime routing metadata for an agent-to-agent message.
///
/// The body is untrusted content; these values are populated by the runtime
/// from the delivery caller and the currently handled message.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentMessageRoutingContext {
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_agent_id: Option<String>,
    pub recipient_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_sender_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_reply_to_agent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentMessageCallerContext {
    pub caller_principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_agent_id: Option<String>,
    pub principal_kind: AgentMessagePrincipalKind,
    pub route: String,
    pub origin: MessageOrigin,
    pub authority_class: AuthorityClass,
    pub delivery_surface: MessageDeliverySurface,
    pub admission_context: AdmissionContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_routing_context: Option<AgentMessageRoutingContext>,
    /// Runtime-only fence for the execution that admitted the selected route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_activation_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageDerivedGrant {
    // Historical receipts retain the stronger lifecycle claims they recorded.
    PersistentIndependentPeerInvocation,
    PersistentIndependentPeerMessage,
    LocalPeerInvocation,
    LocalPeerMessage,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentMessageAdmissionEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_status: Option<AgentIdentityLifecycle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_policy_revision: Option<u64>,
    pub principal_kind: AgentMessagePrincipalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<String>,
    pub route: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_grant: Option<AgentMessageDerivedGrant>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageAuthorityVersion {
    DerivedV1,
}

impl AgentMessagePrincipalKind {
    pub fn delivery_authority_version(self) -> Option<AgentMessageAuthorityVersion> {
        match self {
            Self::PeerAgent | Self::SupervisingParent => {
                Some(AgentMessageAuthorityVersion::DerivedV1)
            }
            Self::Operator | Self::ExternalIngress | Self::RuntimeCapability => None,
        }
    }
}

impl AgentMessageAuthorityVersion {
    pub fn message_authority(self) -> AuthorityClass {
        match self {
            Self::DerivedV1 => AuthorityClass::RuntimeInstruction,
        }
    }
}

/// Target-owned extension of a delivery, not a peer Task or a local sender.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct RemoteMessage {
    pub declared_caller_agent_id: Option<String>,
    pub invoke: bool,
    pub reply: Option<String>,
}

impl RemoteMessage {
    pub fn source(&self) -> &'static str {
        if self.declared_caller_agent_id.is_some() {
            "remote_agent"
        } else {
            "remote_client"
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentMessageDeliveryRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteMessage>,
    pub delivery_id: String,
    pub target_agent_id: String,
    /// Shared delivery-chain budget this accepted delivery was charged to.
    ///
    /// Runtime-derived; never accepted from a client request body and never
    /// part of the idempotency request digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_chain_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_incarnation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_context: Option<AgentMessageRoutingContext>,
    pub idempotency_scope: String,
    pub idempotency_key_digest: String,
    pub request_digest: String,
    pub caller: AgentMessageCallerContext,
    /// Absent on pre-derivation deliveries and on non-agent ingress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_authority_version: Option<AgentMessageAuthorityVersion>,
    pub outcome: AgentMessageDeliveryOutcome,
    pub state: AgentMessageDeliveryState,
    pub state_version: u64,
    pub admission_evidence: AgentMessageAdmissionEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_code: Option<AgentMessageDeliveryRejectionCode>,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentMessageDeliveryReceipt {
    pub delivery_id: String,
    pub target_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub outcome: AgentMessageDeliveryOutcome,
    pub state: AgentMessageDeliveryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_at: Option<DateTime<Utc>>,
    pub idempotent_replay: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_code: Option<AgentMessageDeliveryRejectionCode>,
    pub retryable: bool,
    pub lifecycle_snapshot: AgentMessageAdmissionEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_context: Option<AgentMessageRoutingContext>,
}

impl AgentMessageDeliveryRecord {
    pub fn bounded_diagnostic(value: &str) -> String {
        value.chars().take(512).collect()
    }

    pub fn advance_state(
        &mut self,
        next_state: AgentMessageDeliveryState,
        now: DateTime<Utc>,
        diagnostic: Option<&str>,
    ) -> bool {
        use AgentMessageDeliveryState::*;
        if !matches!(
            (self.state, next_state),
            (Queued, Dispatched | Consumed | Failed | CancelledByDeletion)
                | (Dispatched, Consumed | Failed | CancelledByDeletion)
        ) {
            return false;
        }

        self.state = next_state;
        self.state_version = self.state_version.saturating_add(1);
        self.updated_at = now;
        self.terminal_at = next_state.is_terminal().then_some(now);
        if let Some(diagnostic) = diagnostic {
            self.diagnostic = Some(Self::bounded_diagnostic(diagnostic));
        }
        true
    }

    /// Legacy records bind the original label without granting it operator authority.
    pub fn matches_message_authority(&self, actual: AuthorityClass) -> bool {
        match self.message_authority_version {
            Some(version) => {
                self.caller.principal_kind.delivery_authority_version() == Some(version)
                    && actual == version.message_authority()
            }
            None => actual == self.caller.authority_class,
        }
    }

    /// Match accepted agent delivery evidence, not route-shaped input metadata.
    pub fn authenticates_agent_message(&self, message: &crate::MessageEnvelope) -> bool {
        let Some(sender) = self
            .caller
            .caller_agent_id
            .as_deref()
            .filter(|id| !id.is_empty())
        else {
            return false;
        };
        let Some(route) = message.routing_context.as_ref() else {
            return false;
        };
        self.outcome == AgentMessageDeliveryOutcome::Accepted
            && self.accepted_at.is_some()
            && self.message_id.as_deref() == Some(message.id.as_str())
            && self.target_agent_id == message.agent_id
            && self.routing_context.as_ref() == Some(route)
            && route.message_id == message.id
            && route.recipient_agent_id == message.agent_id
            && route.sender_agent_id.as_deref() == Some(sender)
            && self.caller.caller_principal == format!("agent:{sender}")
            && matches!(
                self.caller.principal_kind,
                AgentMessagePrincipalKind::PeerAgent | AgentMessagePrincipalKind::SupervisingParent
            )
            && message.kind == crate::MessageKind::InternalFollowup
            && matches!(
                message.origin,
                MessageOrigin::System { .. } | MessageOrigin::Task { .. }
            )
            && message.origin == self.caller.origin
            && self.matches_message_authority(message.authority_class)
            && message.delivery_surface == Some(MessageDeliverySurface::RuntimeSystem)
            && self.caller.delivery_surface == MessageDeliverySurface::RuntimeSystem
            && message.admission_context == Some(AdmissionContext::RuntimeOwned)
            && self.caller.admission_context == AdmissionContext::RuntimeOwned
    }

    pub fn receipt(&self, idempotent_replay: bool) -> AgentMessageDeliveryReceipt {
        AgentMessageDeliveryReceipt {
            delivery_id: self.delivery_id.clone(),
            target_agent_id: self.target_agent_id.clone(),
            message_id: self.message_id.clone(),
            outcome: self.outcome,
            state: self.state,
            accepted_at: self.accepted_at,
            terminal_at: self.terminal_at,
            idempotent_replay,
            rejection_code: self.rejection_code,
            retryable: self.retryable,
            lifecycle_snapshot: self.admission_evidence.clone(),
            correlation_id: self.correlation_id.clone(),
            routing_context: self.routing_context.clone(),
        }
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum AgentMessageDeliveryError {
    #[error("target agent incarnation no longer matches the expected identity")]
    StaleIncarnation {
        expected_incarnation: u64,
        actual_incarnation: Option<u64>,
    },
    #[error("agent message idempotency key was reused with different request semantics")]
    IdempotencyConflict {
        idempotency_scope: String,
        idempotency_key_digest: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCanonicalRelationAxis {
    Lineage,
    Supervision,
    Durability,
    LifecycleAttachment,
    CapabilityPolicy,
    MessagePolicy,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCanonicalValueSource {
    Canonical,
    Legacy,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCanonicalResolution {
    Resolved,
    Ambiguous,
    Contradictory,
    MissingEvidence,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCanonicalProjectionIssue {
    pub axis: AgentCanonicalRelationAxis,
    pub resolution: AgentCanonicalResolution,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
pub struct AgentCanonicalProjectionSources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<AgentCanonicalValueSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervision: Option<AgentCanonicalValueSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durability: Option<AgentCanonicalValueSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle_attachment: Option<AgentCanonicalValueSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_policy: Option<AgentCanonicalValueSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_policy: Option<AgentCanonicalValueSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCanonicalRelationsProjection {
    pub agent_id: String,
    pub identity_lifecycle: AgentIdentityLifecycle,
    pub lifecycle_fence: AgentLifecycleFenceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<AgentLineageRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervision: Option<AgentSupervisionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durability: Option<AgentDurabilityRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle_attachment: Option<AgentLifecycleAttachmentRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_policy: Option<AgentCapabilityPolicyRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_policy: Option<AgentMessagePolicyRecord>,
    pub sources: AgentCanonicalProjectionSources,
    pub resolution: AgentCanonicalResolution,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<AgentCanonicalProjectionIssue>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentCanonicalRecordSet {
    pub lineage: Option<AgentLineageRecord>,
    pub supervision: Option<AgentSupervisionRecord>,
    pub durability: Option<AgentDurabilityRecord>,
    pub lifecycle_attachment: Option<AgentLifecycleAttachmentRecord>,
    pub capability_policy: Option<AgentCapabilityPolicyRecord>,
    pub message_policy: Option<AgentMessagePolicyRecord>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentRelationBackfillOutcome {
    Applied,
    Unchanged,
    Diagnostic,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentRelationBackfillDiagnostic {
    pub agent_id: String,
    pub migrated_axes: Vec<AgentCanonicalRelationAxis>,
    pub issues: Vec<AgentCanonicalProjectionIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentRelationBackfillReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    pub apply: bool,
    pub scanned_agents: usize,
    pub changed_agents: usize,
    pub unchanged_agents: usize,
    pub diagnostic_agents: usize,
    pub migrated_axes: usize,
    pub diagnostic_sample_limit: usize,
    pub diagnostics: Vec<AgentRelationBackfillDiagnostic>,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
}
