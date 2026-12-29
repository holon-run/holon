use std::path::PathBuf;

use holon_domain::{AuthorityClass, BriefRecord, ControlAction, MessageEnvelope, TranscriptEntry};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::daemon::RuntimeConfigSurface;

/// Filters the current incarnation only. Acknowledged dead letters are hidden
/// by default but remain in the history and in the unfiltered counts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QueueDispositionsQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disposition: Option<holon_domain::QueueDisposition>,
    #[serde(default)]
    pub include_acknowledged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u16>,
}

impl QueueDispositionsQuery {
    pub fn cursor_position(&self) -> Result<Option<(u64, i64)>, &'static str> {
        self.cursor
            .as_deref()
            .map(|cursor| {
                let invalid = "invalid queue dispositions cursor";
                let (incarnation, seq) = cursor.split_once(':').ok_or(invalid)?;
                let incarnation = incarnation.parse().map_err(|_| invalid)?;
                let seq = seq.parse().map_err(|_| invalid)?;
                if incarnation == 0 || seq <= 0 {
                    return Err(invalid);
                }
                Ok((incarnation, seq))
            })
            .transpose()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QueueDispositionCounts {
    pub degraded: u64,
    pub dead_lettered: u64,
    pub unacknowledged_dead_letters: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QueueDispositionEntry {
    #[serde(flatten)]
    pub decision: holon_domain::QueueDispositionAuditEvent,
    pub disposed_at: chrono::DateTime<chrono::Utc>,
    pub acknowledged_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QueueDispositionsPage {
    pub agent_id: String,
    pub identity_incarnation: u64,
    pub counts: QueueDispositionCounts,
    pub entries: Vec<QueueDispositionEntry>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AckDeadLetterRequest {
    pub identity_incarnation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RenameAgentRequest {
    /// Display name: after trimming, 1–64 Unicode scalar values and no control characters.
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PromoteAgentRequest {
    /// Optional new display name: after trimming, 1–64 Unicode scalar values and no control characters.
    /// Omit to retain the current display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional target incarnation bound at resolution; mismatches are rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_incarnation: Option<u64>,
    /// Optional supervision edge ID bound at resolution; mismatches are rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_supervision_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct PromoteAgentResponse {
    pub ok: bool,
    /// True when this request performed the promotion; false when replaying the
    /// same completed promotion without side effects.
    pub promoted: bool,
    pub already_promoted: bool,
    pub supervision_id: String,
    pub supervisor_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_incarnation: Option<u64>,
    pub closed_at: chrono::DateTime<chrono::Utc>,
    pub detail: holon_domain::AgentDetail,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct DeleteAgentRequest {
    /// Also delete actively supervised, supervision-attached direct children.
    /// Accepts legacy `cascade_private_children` as a serde alias.
    #[serde(default, alias = "cascade_private_children")]
    pub cascade_supervised_children: bool,
    #[serde(default)]
    pub archive: bool,
    /// Present selects the shared safe cleanup admission (#4770, #5526) when
    /// `force` is false, or pins the exact target incarnation for explicit
    /// force delete (#5575) when `force` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_incarnation: Option<u64>,
    /// Explicitly request control-plane force delete for a currently
    /// supervised private ephemeral child (#5575).
    #[serde(default)]
    pub force: bool,
    /// When `force` is true, run a read-only preview with zero side effects
    /// returning `ForceDeletePreviewResponse`.
    #[serde(default)]
    pub dry_run: bool,
    /// Required explicit reason when executing `force` delete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Explicit confirmation required when executing `force` delete.
    #[serde(default)]
    pub confirm: bool,
    /// Optional preview-scope binding token returned by force `dry_run` preview;
    /// rejects submission if descendants or pending impact widened since preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
    /// Force delete archives user deliverables by default; set true to opt out.
    #[serde(default)]
    pub no_archive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ForceDeletePreviewResponse {
    pub ok: bool,
    pub preview: holon_domain::ForceDeletePreview,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionRecordResponse {
    pub ok: bool,
    pub record: holon_domain::AgentDeletionRecordView,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentCleanupPreflightResponse {
    pub ok: bool,
    pub preflight: holon_domain::AgentCleanupPreflight,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DeletionPolicyMigrationPreflightResponse {
    pub ok: bool,
    pub preflight: holon_domain::DeletionPolicyMigrationPreflight,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<holon_domain::AgentDeletionOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<holon_domain::DeletionResourceCounts>,
    pub ok: bool,
    pub created: bool,
    pub identity: holon_domain::AgentIdentityView,
    pub job: holon_domain::AgentDeletionJob,
    /// Advisory declared-caller mismatch warning from the safe cleanup
    /// admission (#4770 rule 1). Never affects the authorization outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_supervision_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionStatusResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<holon_domain::AgentDeletionOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<holon_domain::DeletionResourceCounts>,
    pub identity: holon_domain::AgentIdentityView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<holon_domain::AgentDeletionJob>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DeletionResource {
    pub deletion_id: String,
    pub incarnation: u64,
    pub execution_root_id: String,
    pub status: String,
    pub reason: Option<String>,
    pub retryable: bool,
    pub next_step: String,
    pub version: u64,
    pub attempt_id: Option<String>,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_blocker: Option<String>,
    #[serde(default)]
    pub identity_completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_basis: Option<String>,
    #[serde(default)]
    pub disposal_allowed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RetryDeletionResource {
    pub deletion_id: String,
    pub incarnation: u64,
    pub execution_root_id: String,
    pub expected_version: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionListResponse {
    pub ok: bool,
    /// Deletion jobs parked in `needs_attention`, newest update first.
    /// Each job carries the diagnostic six: deletion_id, agent_id, phase,
    /// attempts, failure_kind, and last_error.
    pub deletions: Vec<holon_domain::AgentDeletionJob>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResolveAgentDeletionRequest {
    pub decision: holon_domain::AgentDeletionResolution,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AgentDeletionResolveResponse {
    pub ok: bool,
    pub identity: holon_domain::AgentIdentityView,
    pub job: holon_domain::AgentDeletionJob,
    pub cleanup: holon_domain::AgentDeletionAbandonCleanup,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, Clone, PartialEq, Eq)]
pub struct ControlPromptRequest {
    pub text: String,
    /// Reject stale conversation pages after an agent ID is recreated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_incarnation: Option<u64>,
    #[serde(default)]
    pub work_item_id: Option<String>,
    #[serde(default)]
    pub attachments: Vec<ControlPromptAttachment>,
    /// Stable caller-generated identity used to safely retry a prompt after
    /// the client loses the HTTP response. Older clients may omit it.
    #[serde(default)]
    pub client_request_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlPromptAttachment {
    Image(ControlPromptImageAttachment),
    File(ControlPromptFileAttachment),
}

impl JsonSchema for ControlPromptAttachment {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ControlPromptAttachment".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "oneOf": [
                generator.subschema_for::<ControlPromptImageAttachment>(),
                generator.subschema_for::<ControlPromptFileAttachment>()
            ],
            "discriminator": {
                "propertyName": "kind",
                "mapping": {
                    "image": "#/components/schemas/ControlPromptImageAttachment",
                    "file": "#/components/schemas/ControlPromptFileAttachment"
                }
            }
        })
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct ControlPromptImageAttachment {
    pub name: Option<String>,
    pub media_type: String,
    pub data_base64: String,
}

impl JsonSchema for ControlPromptImageAttachment {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ControlPromptImageAttachment".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        control_prompt_attachment_schema("image")
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct ControlPromptFileAttachment {
    pub name: Option<String>,
    pub media_type: String,
    pub data_base64: String,
}

impl JsonSchema for ControlPromptFileAttachment {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ControlPromptFileAttachment".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        control_prompt_attachment_schema("file")
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DebugPromptRequest {
    pub text: String,
    pub authority_class: Option<AuthorityClass>,
    pub manifest: Option<bool>,
    pub budget: Option<usize>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskInputRequest {
    pub text: String,
    pub authority_class: Option<AuthorityClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_context: Option<holon_domain::AgentInvocationContext>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskStopRequest {
    pub authority_class: Option<AuthorityClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_context: Option<holon_domain::AgentInvocationContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct BatchGetMessagesRequest {
    #[serde(default)]
    pub message_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BatchGetMessagesResponse {
    pub messages: Vec<MessageEnvelope>,
    #[serde(default)]
    pub missing_message_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct BatchGetBriefsRequest {
    #[serde(default)]
    pub brief_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BatchGetBriefsResponse {
    pub briefs: Vec<BriefRecord>,
    #[serde(default)]
    pub missing_brief_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct BatchGetTranscriptEntriesRequest {
    #[serde(default)]
    pub entry_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BatchGetTranscriptEntriesResponse {
    pub entries: Vec<TranscriptEntry>,
    #[serde(default)]
    pub missing_entry_ids: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTimerRequest {
    pub duration_ms: Option<u64>,
    pub interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar_expression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Display-only title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Trigger message. Do not combine with the legacy `summary` field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    /// Legacy alias for `instruction`.
    pub summary: Option<String>,
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelTimerRequest {
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ControlRequest {
    pub action: ControlAction,
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AbortCurrentRunRequest {
    pub run_id: Option<String>,
    pub mode: Option<String>,
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AttachWorkspaceRequest {
    pub path: String,
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepairWorkspaceRequest {
    /// Absolute workspace path on the daemon host.
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceRepairStatus {
    Repaired,
    Unchanged,
    Blocked,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WorkspaceRepairResponse {
    pub status: WorkspaceRepairStatus,
    pub changed_rows: u32,
    pub reason: Option<String>,
    pub old_workspace_id: Option<String>,
    pub expected_workspace_id: String,
    pub operator_hint: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExitWorkspaceRequest {
    pub authority_class: Option<AuthorityClass>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm_agent_home_recovery: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DetachWorkspaceRequest {
    pub workspace_id: String,
    pub authority_class: Option<AuthorityClass>,
}

/// Workspace switch request aligned with the `SwitchWorkspaceArgs` contract:
/// exactly one of `workspace_id`, `execution_root_id`, or `path`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SwitchWorkspaceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Desired non-exclusive usage intent (`read` or `write`). Writes are
    /// non-exclusive and can interfere across concurrent writers; create a
    /// separate worktree when isolation matters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<holon_domain::WorkspaceUsageIntent>,
    /// Exclusivity flag: `Some(true)` is rejected before mutation;
    /// `Some(false)` explicitly requests non-exclusive semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
    /// Legacy compatibility field: `shared_read` remains read-only;
    /// `exclusive_write` is rejected before mutation with upgrade guidance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<holon_domain::execution_types::WorkspaceAccessMode>,
}

/// Existing-worktree policy aligned with `CreateWorktreeArgs.on_existing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreateWorktreeExistingPolicy {
    Reuse,
    Error,
}

/// Worktree creation request aligned with the `CreateWorktreeArgs` contract.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWorktreeRequest {
    pub workspace_id: String,
    pub branch: String,
    pub base_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default = "default_create_worktree_activate")]
    pub activate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_existing: Option<CreateWorktreeExistingPolicy>,
}

fn default_create_worktree_activate() -> bool {
    true
}

/// Branch policy aligned with `RemoveWorktreeArgs.branch_policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoveWorktreeBranchPolicy {
    Keep,
    DeleteIfMerged,
}

/// Registered-worktree removal request aligned with the `RemoveWorktreeArgs`
/// contract: exactly one of `execution_root_id` or `path`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveWorktreeRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_policy: Option<RemoveWorktreeBranchPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
}

/// Response of the read-only agent worktree summary route.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WorktreeSummaryResponse {
    pub agent_id: String,
    pub summary: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceListQuery {
    pub agent: Option<String>,
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WorkspaceListResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub workspaces: Vec<WorkspaceListEntry>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WorkspaceListEntry {
    pub workspace_id: String,
    pub workspace_anchor: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    pub active: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SetAgentModelRequest {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<holon_domain::model_values::ServiceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ClearAgentModelRequest {
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AcpModelClearTarget {
    All,
    Model,
    ThinkingLevel,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SetAgentAcpModelRequest {
    Set {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_level: Option<String>,
    },
    Clear {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<AcpModelClearTarget>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetAgentTimezoneRequest {
    pub timezone: String,
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ClearAgentTimezoneRequest {
    pub authority_class: Option<AuthorityClass>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAgentRequest {
    pub authority_class: Option<AuthorityClass>,
    pub template: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// Overrides the template's driver. Without either selection, the agent is native.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_driver: Option<holon_domain::AgentExecutionDriver>,
    /// Initial harness model ID, valid only when the resolved driver is ACP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_model: Option<String>,
    /// One-time hint for the language of the new agent's first default
    /// bootstrap reply. It only shapes that single runtime-owned bootstrap
    /// instruction: it never becomes an agent preference, and it does not
    /// affect later turns, existing agents, or explicit initial messages.
    #[serde(default)]
    pub initial_response_language: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteMessageRequest {
    pub target_agent_id: String,
    pub message: String,
    pub invoke: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct RemoteMessageReceipt {
    #[serde(flatten)]
    pub delivery: holon_domain::AgentMessageDeliveryReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct RemoteInvocation {
    pub invocation_id: String,
    pub target_agent_id: String,
    pub message_id: String,
    pub status: String,
    pub reply: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControlAgentSendMessageRequest {
    pub target_agent_id: String,
    pub message: String,
    #[serde(default)]
    pub forward: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_context_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_class: Option<AuthorityClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_context: Option<holon_domain::AgentInvocationContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ControlAgentExecutionDriverInput {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlAgentInvokeTarget {
    ExistingAgent {
        agent_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_timeout_ms: Option<u64>,
    },
    NewSubagent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        template: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default)]
        workspace_mode: holon_domain::ChildAgentWorkspaceMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<holon_domain::AgentModelRequest>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_driver: Option<ControlAgentExecutionDriverInput>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControlAgentInvokeRequest {
    pub target: ControlAgentInvokeTarget,
    pub initial_message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_class: Option<AuthorityClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_context: Option<holon_domain::AgentInvocationContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControlAgentEnqueueRequest {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<holon_domain::Priority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_class: Option<AuthorityClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_context: Option<holon_domain::AgentInvocationContext>,
}
fn control_prompt_attachment_schema(kind: &'static str) -> schemars::Schema {
    schemars::json_schema!({
        "type": "object",
        "properties": {
            "kind": {
                "type": "string",
                "const": kind,
                "enum": [kind]
            },
            "name": {
                "type": ["string", "null"]
            },
            "media_type": {
                "type": "string"
            },
            "data_base64": {
                "type": "string"
            }
        },
        "required": ["kind", "media_type", "data_base64"]
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeConfigReadResponse {
    pub ok: bool,
    pub config_file_path: std::path::PathBuf,
    pub runtime_surface: RuntimeConfigSurface,
    pub reload: RuntimeConfigReloadStatus,
    pub setup: RuntimeSetup,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfigUpdateRequest {
    pub updates: Vec<RuntimeConfigUpdateEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigMigrationRequest {
    #[serde(default)]
    pub write: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfigUpdateEntry {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default)]
    pub unset: bool,
}

/// Modify only the explicit headers of one provider or endpoint.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeProviderHeaderUpdate {
    Set(Vec<String>),
    Unset(Vec<String>),
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct SetRuntimeCredentialRequest {
    pub kind: String,
    #[serde(default)]
    pub material: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub fields: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
pub struct RuntimeCredentialMutationResponse {
    pub ok: bool,
    pub profile: holon_config::CredentialProfileStatus,
    pub reload_generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeConfigUpdateResponse {
    pub ok: bool,
    pub changed: bool,
    pub config_file_path: std::path::PathBuf,
    pub results: Vec<RuntimeConfigUpdateResult>,
    pub runtime_surface: RuntimeConfigSurface,
    pub reload: RuntimeConfigReloadStatus,
    pub setup: RuntimeSetup,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeConfigReloadStatus {
    pub requested_generation: u64,
    pub completed_generation: u64,
    pub state: RuntimeConfigReloadState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Default for RuntimeConfigReloadStatus {
    fn default() -> Self {
        Self {
            requested_generation: 0,
            completed_generation: 0,
            state: RuntimeConfigReloadState::Idle,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeConfigReloadState {
    Idle,
    Applying,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeConfigUpdateResult {
    pub key: String,
    pub effect: RuntimeConfigUpdateEffect,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeConfigUpdateEffect {
    AcceptedRequiresRestart,
    AcceptedReloadScheduled,
    AcceptedNoChange,
    Rejected,
}

/// Safe first-run projection; readiness is local construction, not a live request.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct RuntimeSetup {
    pub status: RuntimeSetupStatus,
    pub default_model: Option<String>,
    pub provider: Option<String>,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeSetupStatus {
    Ready,
    Blocked,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelConfigMigrationStatus {
    Canonical,
    Legacy,
    Invalid,
    Ambiguous,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ModelConfigMigrationField {
    pub location: String,
    pub status: ModelConfigMigrationStatus,
    pub current: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
pub struct ModelConfigMigrationStoreReport {
    pub changed: bool,
    pub fields: Vec<ModelConfigMigrationField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ModelConfigMigrationReport {
    pub ok: bool,
    pub write: bool,
    pub changed: bool,
    pub config_file_path: PathBuf,
    pub runtime_db_path: PathBuf,
    pub config: ModelConfigMigrationStoreReport,
    pub agent_state: ModelConfigMigrationStoreReport,
}

#[cfg(test)]
mod create_request_tests;

#[cfg(test)]
mod delete_request_compat_tests;
