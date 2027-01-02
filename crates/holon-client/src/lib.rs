//! HTTP, Unix socket, and SSE client for the Holon control plane.

pub mod http_dto;
pub mod local_config;
pub mod oidc_login;
pub mod profile_auth;
pub mod session_store;
pub mod transport_security;
pub mod wire;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

use crate::{
    http_dto::{AgentStateSnapshotDto, SlimAgentDto},
    wire::{
        AgentDeletionListResponse, AgentDeletionResolveResponse, AgentDeletionResponse,
        AgentDeletionStatusResponse, AttachWorkspaceRequest, BatchGetBriefsRequest,
        BatchGetBriefsResponse, BatchGetMessagesRequest, BatchGetMessagesResponse,
        BatchGetTranscriptEntriesRequest, BatchGetTranscriptEntriesResponse, CancelTimerRequest,
        ClearAgentModelRequest, ControlPromptRequest, CreateAgentRequest, CreateTimerRequest,
        CreateWorktreeRequest, DebugPromptRequest, DeleteAgentRequest, DetachWorkspaceRequest,
        ExitWorkspaceRequest, ModelConfigMigrationRequest, PerformanceDiagnosticsSnapshot,
        PromoteAgentRequest, PromoteAgentResponse, RemoveWorktreeRequest, RenameAgentRequest,
        RepairWorkspaceRequest, ResolveAgentDeletionRequest, RuntimeConfigReadResponse,
        RuntimeConfigUpdateRequest, RuntimeConfigUpdateResponse, RuntimeShutdownResponse,
        RuntimeStatusResponse, SetAgentModelRequest, SwitchWorkspaceRequest, TaskInputRequest,
        TaskStopRequest, WorkspaceRepairResponse, WorktreeSummaryResponse,
    },
};
use holon_domain::{
    execution_types::ExecutionSnapshot, model_values::BuiltInModelMetadata,
    work_item_scheduling::WorkItemSchedulingProjection, AgentDetail, AgentListEntry,
    AgentModelState, AgentSummary, AgentTreeProjection, AuthorityClass, BriefRecord,
    ExternalTriggerStateSnapshot, MessageEnvelope, OperatorNotificationRecord,
    ResolvedModelAvailability, RuntimeErrorContext, RuntimeErrorDomain, TaskInputResult,
    TaskOutputResult, TaskRecord, TaskStatusSnapshot, TaskStopResult, TimerContentPatch,
    TimerRecord, ToolExecutionRecord, TranscriptEntry, TurnTerminalRecord, WorkItemRecord,
    HOLON_CALLER_AGENT_ID_HEADER,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TuiNetworkPolicy {
    pub connect_timeout: Duration,
    /// Maximum quiet interval while waiting for response headers or body chunks.
    pub read_idle_timeout: Duration,
    /// Maximum quiet interval between parsed SSE events after the stream is open.
    pub stream_idle_timeout: Duration,
}

pub const TUI_LOCAL_NETWORK_POLICY: TuiNetworkPolicy = TuiNetworkPolicy {
    connect_timeout: Duration::from_secs(2),
    read_idle_timeout: Duration::from_secs(10),
    stream_idle_timeout: Duration::from_secs(45),
};

pub const TUI_REMOTE_NETWORK_POLICY: TuiNetworkPolicy = TuiNetworkPolicy {
    connect_timeout: Duration::from_secs(5),
    read_idle_timeout: Duration::from_secs(30),
    stream_idle_timeout: Duration::from_secs(45),
};

/// Settings used by local control requests and TUI client state.
#[derive(Clone)]
pub struct ConnectionConfig {
    pub home_dir: PathBuf,
    pub default_agent_id: String,
    pub socket_path: PathBuf,
    pub control_token: Option<String>,
    pub http_addr: String,
}

#[derive(Clone)]
pub struct LocalClient {
    config: ConnectionConfig,
    http: reqwest::Client,
    remote: Option<RemoteConnection>,
    network: TuiNetworkPolicy,
    /// Optional control-request provenance, not authentication material.
    caller_agent_id: Option<String>,
}

#[derive(Clone)]
pub struct RemoteConnection {
    profile_name: Option<String>,
    origin: holon_config::NormalizedOrigin,
    base_url: String,
    auth: RemoteAuthMode,
    lan_http_confirmed: bool,
    resolver: Arc<dyn transport_security::HostResolver>,
}

#[derive(Clone)]
enum RemoteAuthMode {
    Anonymous,
    LegacyBearer(String),
    ProfileToken(String),
    ProfileSession {
        store: session_store::ProfileSessionStore,
        key: session_store::SessionLookupKey,
        credential: String,
    },
}

impl std::fmt::Debug for RemoteConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteConnection")
            .field("profile_name", &self.profile_name)
            .field("base_url", &self.base_url)
            .field("auth_label", &self.auth_label())
            .field("lan_http_confirmed", &self.lan_http_confirmed)
            .finish()
    }
}

impl RemoteConnection {
    fn auth_label(&self) -> &'static str {
        match &self.auth {
            RemoteAuthMode::Anonymous => "none",
            RemoteAuthMode::LegacyBearer(_) => "bearer",
            RemoteAuthMode::ProfileToken(_) => "token",
            RemoteAuthMode::ProfileSession { .. } => "session",
        }
    }

    fn bearer_secret_after_session_check(&self) -> Result<Option<&str>> {
        match &self.auth {
            RemoteAuthMode::Anonymous => Ok(None),
            RemoteAuthMode::LegacyBearer(token) | RemoteAuthMode::ProfileToken(token) => {
                Ok(Some(token.as_str()))
            }
            RemoteAuthMode::ProfileSession {
                store,
                key,
                credential,
            } => {
                let current = store.load_matching(key)?;
                match current {
                    Some(record) if record.credential == *credential => {
                        Ok(Some(credential.as_str()))
                    }
                    Some(_) => Err(profile_auth::SessionRevokedError {
                        profile: key.profile.clone(),
                        reason: "local session was replaced; re-open with the active session"
                            .to_string(),
                    }
                    .into()),
                    None => Err(profile_auth::SessionRevokedError {
                        profile: key.profile.clone(),
                        reason:
                            "local session was cleared (logged out); re-authentication required"
                                .to_string(),
                    }
                    .into()),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceAttachResponse {
    pub ok: bool,
    pub agent_id: String,
    pub workspace_id: String,
    pub workspace_anchor: std::path::PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceExitResponse {
    pub ok: bool,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceDetachResponse {
    pub ok: bool,
    pub agent_id: String,
    pub workspace_id: String,
}

#[derive(Debug, Clone, Copy)]
pub enum WorkspaceListView<'a> {
    Caller,
    Agent(&'a str),
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugPromptResponse {
    pub ok: bool,
    pub agent_id: String,
    pub dump: String,
}

/// Response of `POST /control/agents/{id}/repair`. The detail is a snapshot
/// taken when the background bootstrap reconcile was kicked; `job_id` is set
/// when a reconcile is running and can be polled.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairAgentResponse {
    #[serde(default)]
    pub ok: bool,
    pub detail: AgentDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsResponse {
    #[serde(default)]
    pub available_models: Vec<BuiltInModelMetadata>,
    #[serde(default)]
    pub model_availability: Vec<ResolvedModelAvailability>,
    #[serde(default)]
    pub model_discovery_cache: Vec<holon_provider::model_discovery::ModelDiscoveryCacheStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateSessionSnapshot {
    pub current_run_id: Option<String>,
    pub pending_count: usize,
    pub last_turn: Option<TurnTerminalRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StateWorkspaceSnapshot {
    #[serde(default)]
    pub workspaces: Vec<holon_domain::AgentWorkspaceInfo>,
}

impl StateWorkspaceSnapshot {
    /// Returns the active workspace entry, if any.
    pub fn active_workspace(&self) -> Option<&holon_domain::AgentWorkspaceInfo> {
        self.workspaces.iter().find(|w| w.is_active)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStateSnapshot {
    pub agent: AgentSummary,
    pub session: StateSessionSnapshot,
    pub tasks: Vec<TaskRecord>,
    #[serde(default)]
    pub timers: Vec<TimerRecord>,
    #[serde(default)]
    pub work_items: Vec<WorkItemSchedulingProjection>,
    #[serde(default)]
    pub external_triggers: Vec<ExternalTriggerStateSnapshot>,
    #[serde(default)]
    pub operator_notifications: Vec<OperatorNotificationRecord>,
    #[serde(default)]
    pub workspace: StateWorkspaceSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<ExecutionSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPromptResponse {
    pub ok: bool,
    pub agent_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct EventStreamRequest {
    pub after_seq: Option<u64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct EventPageRequest {
    pub before_seq: Option<u64>,
    pub after_seq: Option<u64>,
    pub limit: Option<usize>,
    pub order: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventPageResponse {
    pub events: Vec<StreamEventEnvelope>,
    #[serde(default)]
    pub event_log_epoch: String,
    #[serde(default)]
    pub contract_version: u32,
    pub oldest_seq: Option<u64>,
    pub newest_seq: Option<u64>,
    #[serde(default)]
    pub next_before_seq: Option<u64>,
    #[serde(default)]
    pub next_after_seq: Option<u64>,
    #[serde(default)]
    pub cursor_seq: Option<u64>,
    pub has_older: bool,
    pub has_newer: bool,
    pub order: String,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StreamEventEnvelope {
    pub id: String,
    pub event_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_log_epoch: Option<String>,
    pub ts: chrono::DateTime<Utc>,
    pub agent_id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    /// Registry payload schema; absent on schema-less legacy events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_schema: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_schema_version: Option<u32>,
    pub payload: Value,
    /// Additive classification emitted while `events.projection-effect.v1`
    /// is advertised; absent on older envelopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_effect: Option<holon_domain::runtime_event::ProjectionEffect>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentStreamEvent {
    pub id: String,
    pub event: String,
    pub data: StreamEventEnvelope,
    /// Envelope contract version declared once per stream by the server
    /// (`x-holon-event-contract-version`), not per event.
    pub contract_version: u32,
}

pub struct LocalEventStream {
    transport: EventStreamTransport,
    frame_buffer: Vec<u8>,
    idle_timeout: Duration,
    contract_version: u32,
}

#[derive(Debug, Clone)]
pub struct LocalHttpError {
    pub path: String,
    pub status_code: u16,
    pub request_id: Option<String>,
    pub message: String,
    pub code: Option<String>,
    pub hint: Option<String>,
    pub domain: Option<RuntimeErrorDomain>,
    pub retryable: Option<bool>,
    pub context: std::collections::BTreeMap<String, String>,
    pub correlation: Box<RuntimeErrorContext>,
    /// Top-level error-envelope fields outside the fixed envelope, kept as
    /// sent by the server (for example a 409 `reason`); empty when the body
    /// was not a JSON error envelope.
    pub extensions: std::collections::BTreeMap<String, serde_json::Value>,
}

fn sanitize_client_diagnostic_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return None;
    }
    if trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn sanitize_client_request_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn request_id_from_headers(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(sanitize_client_request_id)
}

fn runtime_domain_token(domain: RuntimeErrorDomain) -> &'static str {
    match domain {
        RuntimeErrorDomain::Runtime => "runtime",
        RuntimeErrorDomain::Storage => "storage",
        RuntimeErrorDomain::Policy => "policy",
        RuntimeErrorDomain::Io => "io",
        RuntimeErrorDomain::Conflict => "conflict",
        RuntimeErrorDomain::NotFound => "not_found",
        RuntimeErrorDomain::Validation => "validation",
        RuntimeErrorDomain::Provider => "provider",
        RuntimeErrorDomain::Tool => "tool",
        RuntimeErrorDomain::Task => "task",
        RuntimeErrorDomain::Http => "http",
        RuntimeErrorDomain::Unknown => "unknown",
    }
}

fn known_public_deletion_message_for_code(code: &str) -> Option<&'static str> {
    match code {
        "runtime_db_outcome_unknown" => Some("runtime database operation outcome is unknown"),
        "runtime_db_busy" => Some("runtime database is temporarily busy"),
        "runtime_db_locked" => Some("runtime database is locked"),
        "runtime_db_full" => Some("runtime database is full"),
        "runtime_db_constraint" => Some("runtime database constraint failed"),
        "runtime_db_readonly" => Some("runtime database is read-only"),
        "runtime_db_corrupt" => Some("runtime database integrity error"),
        "runtime_db_io_error" => Some("runtime database I/O error"),
        "runtime_db_aborted" => Some("runtime database operation aborted"),
        "runtime_db_quarantined" => Some("runtime database is quarantined"),
        "runtime_db_error" => Some("runtime database operation failed"),
        "agent_mutation_busy" => Some("target agent mutation owner is temporarily busy"),
        "agent_mutation_owner_replaced" => Some("target agent mutation owner was replaced"),
        "agent_reconciliation_pending" => {
            Some("target agent is awaiting reconciliation of a prior mutation")
        }
        "runtime_commit_outcome_unknown" => {
            Some("prior runtime mutation commit outcome is unknown")
        }
        "runtime_post_commit_publication_failed" => {
            Some("runtime mutation committed but derived publication failed")
        }
        "runtime_invariant_violation" => Some("runtime invariant check failed"),
        "runtime_host_unavailable" => Some("runtime host is no longer available"),
        "runtime_task_cancelled" | "runtime_task_panicked" => {
            Some("runtime background task did not complete")
        }
        "agent_quarantined" => Some("target agent is temporarily unavailable"),
        "io_error" => Some("I/O operation failed"),
        _ => None,
    }
}

fn known_public_deletion_hint_for_code(
    code: &str,
    already_accepted: bool,
    proven_not_accepted: bool,
    proven_not_accepted_and_rolled_back: bool,
) -> Option<&'static str> {
    match code {
        "runtime_db_outcome_unknown" => Some(if already_accepted {
            "inspect current deletion status; deletion was already accepted"
        } else {
            "reconcile whether the operation already took effect before resubmitting"
        }),
        "runtime_db_busy" => Some(if already_accepted {
            "inspect current deletion status; deletion was already accepted"
        } else if proven_not_accepted_and_rolled_back {
            "retry the operation after the confirmed rollback"
        } else {
            "inspect current deletion status before retrying"
        }),
        "runtime_db_locked" => Some(if already_accepted {
            "inspect current deletion status; deletion was already accepted"
        } else {
            "inspect the original operation's transaction outcome before retrying"
        }),
        "runtime_db_full" => Some(if already_accepted {
            "free disk space and inspect current deletion status"
        } else {
            "free disk space and inspect current deletion status before retrying"
        }),
        "runtime_db_readonly" => Some("check database file and directory permissions"),
        "runtime_db_corrupt" => Some("preserve database files and perform offline recovery"),
        "runtime_db_io_error" => Some(if already_accepted {
            "check storage availability and inspect current deletion status"
        } else {
            "check storage availability and inspect transaction outcome before retrying"
        }),
        "runtime_db_quarantined" => Some("preserve database sidecars and perform offline recovery"),
        "agent_mutation_busy" | "agent_mutation_owner_replaced" => Some(if already_accepted {
            "inspect current deletion status; deletion was already accepted"
        } else if proven_not_accepted {
            "retry the request"
        } else {
            "inspect current deletion status before retrying"
        }),
        "agent_reconciliation_pending" => Some(if already_accepted || !proven_not_accepted {
            "inspect current deletion status after reconciliation completes"
        } else {
            "retry after reconciliation completes"
        }),
        "runtime_commit_outcome_unknown"
        | "runtime_post_commit_publication_failed"
        | "runtime_task_cancelled"
        | "runtime_task_panicked" => Some(if already_accepted {
            "inspect current deletion status; deletion was already accepted"
        } else {
            "inspect current deletion status before resubmitting"
        }),
        "runtime_invariant_violation" => {
            Some("do not blindly retry; inspect agent state and recover")
        }
        "agent_quarantined" => Some(if already_accepted {
            "inspect agent quarantine and current deletion status"
        } else {
            "inspect agent quarantine state before retrying"
        }),
        _ => None,
    }
}

fn is_known_public_deletion_diagnostic_code(code: &str) -> bool {
    known_public_deletion_message_for_code(code).is_some()
        || matches!(
            code,
            "agent_deleting"
                | "agent_deleted"
                | "agent_delete_forbidden"
                | "agent_not_found"
                | "not_found"
                | "forbidden"
                | "unauthorized"
                | "runtime_error"
                | "unclassified_server_error"
        )
}

impl LocalHttpError {
    pub fn has_code(&self, expected: &str) -> bool {
        self.code.as_deref() == Some(expected)
    }

    pub fn carries_public_deletion_diagnostics(&self) -> bool {
        self.status_code >= 500
            || self.context.contains_key("deletion_stage")
            || self.context.contains_key("deletion_accepted")
    }

    /// Return a copy whose human-readable `message`, `code`, and `hint` are
    /// restricted to known static summaries and context-consistent static
    /// recovery hints, preventing raw SQL, paths, credentials, error chains,
    /// poisoned server error codes, or misleading rollback/resubmit prompts on
    /// already-accepted deletions.
    pub fn with_sanitized_public_deletion_display(&self) -> Self {
        let mut sanitized = self.clone();
        let deletion_accepted = self.context.get("deletion_accepted").map(String::as_str);
        let persistence_certainty = self
            .context
            .get("persistence_certainty")
            .or_else(|| self.context.get("certainty"))
            .map(String::as_str);
        let already_accepted = deletion_accepted == Some("accepted")
            || self.context.get("commit_state").map(String::as_str) == Some("committed");
        let proven_not_accepted = !already_accepted && deletion_accepted == Some("not_accepted");
        let proven_not_accepted_and_rolled_back =
            proven_not_accepted && persistence_certainty == Some("definitely_not_committed");
        match self
            .code
            .as_deref()
            .map(str::trim)
            .and_then(|code| known_public_deletion_message_for_code(code).map(|msg| (code, msg)))
        {
            Some((known_code, safe_message)) => {
                let safe_hint = known_public_deletion_hint_for_code(
                    known_code,
                    already_accepted,
                    proven_not_accepted,
                    proven_not_accepted_and_rolled_back,
                );
                sanitized.code = Some(known_code.to_owned());
                sanitized.message = safe_message.to_owned();
                sanitized.hint = safe_hint.map(ToOwned::to_owned);
            }
            None => {
                sanitized.code = None;
                sanitized.message = "public agent deletion failed".to_owned();
                sanitized.hint = None;
            }
        }
        sanitized
    }

    /// Strictly allowlisted, bounded scalar key/value pairs for non-force
    /// public agent deletion failure attribution. Never includes `message`,
    /// `hint`, raw paths, SQL, credentials, request bodies, or error chains.
    pub fn sanitized_deletion_diagnostic_fields(
        &self,
        default_operation: &'static str,
        default_deletion_stage: &'static str,
        default_accepted: &'static str,
    ) -> Vec<(&'static str, String)> {
        let request_id = self
            .request_id
            .as_deref()
            .and_then(sanitize_client_request_id)
            .unwrap_or_else(|| "missing".to_owned());
        let domain = self
            .domain
            .map(runtime_domain_token)
            .unwrap_or("unknown")
            .to_owned();
        let code = self
            .code
            .as_deref()
            .map(str::trim)
            .filter(|code| is_known_public_deletion_diagnostic_code(code))
            .unwrap_or("unknown")
            .to_owned();
        let retryable = match self.retryable {
            Some(true) => "true",
            Some(false) => "false",
            None => "unknown",
        }
        .to_owned();
        let actor = self
            .context
            .get("actor")
            .and_then(|v| sanitize_client_diagnostic_token(v))
            .unwrap_or_else(|| "control_request".to_owned());
        let operation = self
            .context
            .get("operation")
            .and_then(|v| sanitize_client_diagnostic_token(v))
            .unwrap_or_else(|| default_operation.to_owned());
        let deletion_stage = self
            .context
            .get("deletion_stage")
            .or_else(|| self.context.get("stage"))
            .and_then(|v| sanitize_client_diagnostic_token(v))
            .unwrap_or_else(|| default_deletion_stage.to_owned());
        let phase = self
            .context
            .get("phase")
            .and_then(|v| sanitize_client_diagnostic_token(v))
            .unwrap_or_else(|| "unknown".to_owned());
        let deletion_accepted = match self.context.get("deletion_accepted").map(String::as_str) {
            Some("accepted") => "accepted",
            Some("not_accepted") => "not_accepted",
            Some("unknown") => "unknown",
            _ => default_accepted,
        }
        .to_owned();
        let persistence_certainty = match self
            .context
            .get("persistence_certainty")
            .or_else(|| self.context.get("certainty"))
            .map(String::as_str)
        {
            Some("definitely_not_committed") => "definitely_not_committed",
            Some("indeterminate") => "indeterminate",
            Some("committed") => "committed",
            Some("not_applicable") => "not_applicable",
            _ => "unknown",
        }
        .to_owned();

        let sqlite_code = self
            .context
            .get("sqlite_code")
            .and_then(|v| v.trim().parse::<i32>().ok());
        let sqlite_extended_code = self
            .context
            .get("sqlite_extended_code")
            .and_then(|v| v.trim().parse::<i32>().ok());
        let sqlite_code_status = if sqlite_code.is_some() || sqlite_extended_code.is_some() {
            "present"
        } else {
            "missing"
        }
        .to_owned();
        let error_category = self
            .context
            .get("error_category")
            .and_then(|v| sanitize_client_diagnostic_token(v))
            .unwrap_or_else(|| {
                if sqlite_code.is_some() || sqlite_extended_code.is_some() {
                    "sqlite_failure".to_owned()
                } else {
                    "unclassified_no_sqlite_code".to_owned()
                }
            });

        let mut fields = vec![
            ("request_id", request_id),
            ("http_status", self.status_code.to_string()),
            ("domain", domain),
            ("code", code),
            ("retryable", retryable),
            ("actor", actor),
            ("operation", operation),
            ("deletion_stage", deletion_stage),
            ("phase", phase),
            ("deletion_accepted", deletion_accepted),
            ("persistence_certainty", persistence_certainty),
            ("sqlite_code_status", sqlite_code_status),
        ];
        if let Some(primary) = sqlite_code {
            fields.push(("sqlite_code", primary.to_string()));
        }
        if let Some(extended) = sqlite_extended_code {
            fields.push(("sqlite_extended_code", extended.to_string()));
        }
        fields.push(("error_category", error_category));
        if let Some(missing_evidence) = self
            .context
            .get("missing_evidence")
            .and_then(|v| sanitize_client_diagnostic_token(v))
        {
            fields.push(("missing_evidence", missing_evidence));
        }
        if let Some(deletion_id) = self
            .context
            .get("deletion_id")
            .and_then(|v| sanitize_client_diagnostic_token(v))
        {
            fields.push(("deletion_id", deletion_id));
        }
        if let Some(created) = self
            .context
            .get("deletion_job_created")
            .map(String::as_str)
            .filter(|v| matches!(*v, "true" | "false"))
        {
            fields.push(("deletion_job_created", created.to_owned()));
        }
        fields
    }

    pub fn format_sanitized_deletion_diagnostics(
        &self,
        default_operation: &'static str,
        default_deletion_stage: &'static str,
        default_accepted: &'static str,
    ) -> String {
        self.sanitized_deletion_diagnostic_fields(
            default_operation,
            default_deletion_stage,
            default_accepted,
        )
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
    }

    fn code_suffix(&self) -> String {
        self.code
            .as_deref()
            .map(|code| format!(" [{code}]"))
            .unwrap_or_default()
    }

    fn hint_suffix(&self) -> String {
        self.hint
            .as_deref()
            .map(|hint| format!(" Hint: {hint}"))
            .unwrap_or_default()
    }
}

fn api_path(path: &str) -> String {
    if path == "/" || path == "/api" {
        "/api".to_string()
    } else if path.starts_with("/api/") {
        path.to_string()
    } else {
        format!("/api{path}")
    }
}

impl std::fmt::Display for LocalHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} returned HTTP {}: {}{}{}",
            self.path,
            self.status_code,
            self.message,
            self.code_suffix(),
            self.hint_suffix()
        )
    }
}

impl std::error::Error for LocalHttpError {}

pub const CONTROL_REQUEST_NOT_SENT_CODE: &str = "control_request_not_sent";
pub const CONNECTOR_CALL_RESULT_UNKNOWN_CODE: &str = "connector_call_result_unknown";

const CONTROL_REQUEST_NOT_SENT_HINT: &str =
    "The request was not sent to the Holon daemon before this failure.";
const CONNECTOR_CALL_RESULT_UNKNOWN_HINT: &str =
    "The request was already sent to the runtime host; disconnecting cancels the in-flight daemon request, but upstream side effects may already have occurred and the outcome is unknown. Do not retry automatically; verify upstream state before retrying (or increase connector request_timeout_ms / --timeout if the call legitimately runs longer).";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlRequestFailureKind {
    /// Failure occurred before the HTTP request was completely written and flushed.
    RequestNotSent,
    /// Client timeout, EOF, or connection/read error occurred after the request
    /// was written and flushed; upstream execution outcome is unknown.
    ConnectorCallResultUnknown,
}

impl ControlRequestFailureKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::RequestNotSent => CONTROL_REQUEST_NOT_SENT_CODE,
            Self::ConnectorCallResultUnknown => CONNECTOR_CALL_RESULT_UNKNOWN_CODE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRequestError {
    pub kind: ControlRequestFailureKind,
    pub path: String,
    pub message: String,
    pub hint: String,
}

impl ControlRequestError {
    pub fn not_sent(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind: ControlRequestFailureKind::RequestNotSent,
            path: path.into(),
            message: message.into(),
            hint: CONTROL_REQUEST_NOT_SENT_HINT.to_string(),
        }
    }

    pub fn result_unknown(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind: ControlRequestFailureKind::ConnectorCallResultUnknown,
            path: path.into(),
            message: message.into(),
            hint: CONNECTOR_CALL_RESULT_UNKNOWN_HINT.to_string(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    pub fn has_code(&self, expected: &str) -> bool {
        self.code() == expected
    }
}

impl std::fmt::Display for ControlRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [{}] Hint: {}", self.message, self.code(), self.hint)
    }
}

impl std::error::Error for ControlRequestError {}

/// Shared absolute deadline budget for a single `holon connector call`
/// operation, spanning preparation (default-agent lookup / remote DNS
/// resolution), connection, request write/flush, and response reading.
#[derive(Debug, Clone, Copy)]
pub struct ConnectorCallBudget {
    timeout: Duration,
    deadline: tokio::time::Instant,
}

impl ConnectorCallBudget {
    pub fn start(timeout: Duration) -> Result<Self> {
        Self::start_for_path("/api", timeout)
    }

    pub(crate) fn start_for_path(path: &str, timeout: Duration) -> Result<Self> {
        if timeout.is_zero() {
            return Err(ControlRequestError::not_sent(
                path,
                "connector call timeout must be greater than zero",
            )
            .into());
        }
        Ok(Self {
            timeout,
            deadline: tokio::time::Instant::now() + timeout,
        })
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn format_timeout(&self) -> String {
        format_duration(self.timeout)
    }

    pub fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    pub fn remaining(&self) -> Option<Duration> {
        remaining_before_deadline(self.deadline)
    }
}

enum EventStreamTransport {
    Http(reqwest::Response),
    #[cfg(unix)]
    Unix(UnixEventStream),
}

#[cfg(unix)]
struct UnixEventStream {
    stream: tokio::net::UnixStream,
    body_buffer: Vec<u8>,
    chunked: bool,
    /// Stream-level envelope contract version read from the response headers.
    contract_version: u32,
    current_chunk_size: Option<usize>,
    eof: bool,
}

async fn read_http_response_body(
    mut response: reqwest::Response,
    path: &str,
    network: TuiNetworkPolicy,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let chunk = tokio::time::timeout(network.read_idle_timeout, response.chunk())
            .await
            .map_err(|_| {
                anyhow!(
                    "read idle timeout after {} for {}",
                    format_duration(network.read_idle_timeout),
                    path
                )
            })?
            .with_context(|| format!("failed to read response body for {path}"))?;
        let Some(chunk) = chunk else {
            return Ok(body);
        };
        body.extend_from_slice(&chunk);
    }
}

fn remaining_before_deadline(deadline: tokio::time::Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(tokio::time::Instant::now())
        .filter(|remaining| !remaining.is_zero())
}

fn pre_send_budget(default: Duration, deadline: Option<tokio::time::Instant>) -> Option<Duration> {
    match deadline {
        Some(deadline) => {
            remaining_before_deadline(deadline).map(|remaining| remaining.min(default))
        }
        None => Some(default),
    }
}

async fn read_http_response_body_for_connector_call(
    mut response: reqwest::Response,
    path: &str,
    network: TuiNetworkPolicy,
    timeout: Option<Duration>,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let chunk_result = match (timeout, deadline) {
            (Some(limit), Some(deadline)) => {
                let Some(remaining) = remaining_before_deadline(deadline) else {
                    return Err(ControlRequestError::result_unknown(
                        path,
                        format!(
                            "connector call timed out after {} waiting for remote response {path}; result is unknown",
                            format_duration(limit)
                        ),
                    )
                    .into());
                };
                match tokio::time::timeout(remaining, response.chunk()).await {
                    Ok(result) => result,
                    Err(_) => {
                        return Err(ControlRequestError::result_unknown(
                            path,
                            format!(
                                "connector call timed out after {} waiting for remote response {path}; result is unknown",
                                format_duration(limit)
                            ),
                        )
                        .into());
                    }
                }
            }
            _ => match tokio::time::timeout(network.read_idle_timeout, response.chunk()).await {
                Ok(result) => result,
                Err(_) => {
                    return Err(ControlRequestError::result_unknown(
                        path,
                        format!(
                            "read idle timeout after {} while reading remote response {path}; result is unknown",
                            format_duration(network.read_idle_timeout)
                        ),
                    )
                    .into());
                }
            },
        };
        let chunk = chunk_result.map_err(|err| {
            ControlRequestError::result_unknown(
                path,
                format!(
                    "connection error reading remote response {path} ({err}); result is unknown"
                ),
            )
        })?;
        let Some(chunk) = chunk else {
            return Ok(body);
        };
        body.extend_from_slice(&chunk);
    }
}

async fn read_connector_call_response(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
    path: &str,
    transport: &str,
    network: TuiNetworkPolicy,
    timeout: Option<Duration>,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let mut body = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read_result = match (timeout, deadline) {
            (Some(limit), Some(deadline)) => {
                let Some(remaining) = remaining_before_deadline(deadline) else {
                    return Err(ControlRequestError::result_unknown(
                        path,
                        format!(
                            "connector call timed out after {} waiting for {transport} response {path}; result is unknown",
                            format_duration(limit)
                        ),
                    )
                    .into());
                };
                match tokio::time::timeout(remaining, stream.read(&mut buffer)).await {
                    Ok(result) => result,
                    Err(_) => {
                        return Err(ControlRequestError::result_unknown(
                            path,
                            format!(
                                "connector call timed out after {} waiting for {transport} response {path}; result is unknown",
                                format_duration(limit)
                            ),
                        )
                        .into());
                    }
                }
            }
            _ if body.is_empty() => stream.read(&mut buffer).await,
            _ => match tokio::time::timeout(network.read_idle_timeout, stream.read(&mut buffer))
                .await
            {
                Ok(result) => result,
                Err(_) => {
                    return Err(ControlRequestError::result_unknown(
                        path,
                        format!(
                            "read idle timeout after {} while reading {transport} response {path}; result is unknown",
                            format_duration(network.read_idle_timeout)
                        ),
                    )
                    .into());
                }
            },
        };
        let read = read_result.map_err(|err| {
            ControlRequestError::result_unknown(
                path,
                format!(
                    "connection error waiting for {transport} response {path} ({err}); result is unknown"
                ),
            )
        })?;
        if read == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&buffer[..read]);
    }
}

#[derive(Clone, Copy)]
enum ResponseStart {
    #[cfg(any(unix, test))]
    ReadIdleTimeout,
    WaitForDiscovery,
}

async fn read_daemon_response(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
    path: &str,
    transport: &str,
    network: TuiNetworkPolicy,
    response_start: ResponseStart,
) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let mut body = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read =
            if body.is_empty() && matches!(response_start, ResponseStart::WaitForDiscovery) {
                stream.read(&mut buffer).await
            } else {
                tokio::time::timeout(network.read_idle_timeout, stream.read(&mut buffer))
                    .await
                    .map_err(|_| {
                        anyhow!(
                            "read idle timeout after {} for {transport} response {path}",
                            format_duration(network.read_idle_timeout)
                        )
                    })?
            }
            .with_context(|| format!("failed to read {transport} response for {path}"))?;
        if read == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&buffer[..read]);
    }
}

impl LocalClient {
    pub fn new(config: impl Into<ConnectionConfig>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(TUI_LOCAL_NETWORK_POLICY.connect_timeout)
            .build()
            .context("failed to build local control client")?;
        Ok(Self {
            config: config.into(),
            http,
            remote: None,
            network: TUI_LOCAL_NETWORK_POLICY,
            caller_agent_id: None,
        })
    }

    /// Declare the ambient agent caller for subsequent control requests.
    /// This is provenance and a possible default, not authentication or
    /// a replacement for the explicit target.
    pub fn with_caller_agent_id(mut self, caller_agent_id: Option<String>) -> Result<Self> {
        if let Some(caller) = caller_agent_id.as_deref() {
            validate_header_value(HOLON_CALLER_AGENT_ID_HEADER, caller)?;
            holon_domain::ids::validate_agent_id_format(caller)?;
        }
        self.caller_agent_id = caller_agent_id;
        Ok(self)
    }

    pub fn remote(
        config: impl Into<ConnectionConfig>,
        base_url: impl Into<String>,
        token: impl Into<String>,
    ) -> Result<Self> {
        Self::remote_with_policy(
            config,
            base_url,
            token,
            false,
            Arc::new(transport_security::SystemHostResolver),
        )
    }

    pub fn remote_with_policy(
        config: impl Into<ConnectionConfig>,
        base_url: impl Into<String>,
        token: impl Into<String>,
        lan_http_confirmed: bool,
        resolver: Arc<dyn transport_security::HostResolver>,
    ) -> Result<Self> {
        let base_url = normalize_remote_base_url(base_url.into())?;
        let origin = holon_config::normalize_profile_origin(&base_url)?;
        let token = token.into();
        if token.trim().is_empty() {
            return Err(anyhow!("remote TUI token must not be empty"));
        }
        let http = reqwest::Client::builder()
            .connect_timeout(TUI_REMOTE_NETWORK_POLICY.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("failed to build remote control client")?;
        Ok(Self {
            config: config.into(),
            http,
            remote: Some(RemoteConnection {
                profile_name: None,
                origin,
                base_url,
                auth: RemoteAuthMode::LegacyBearer(token),
                lan_http_confirmed,
                resolver,
            }),
            network: TUI_REMOTE_NETWORK_POLICY,
            caller_agent_id: None,
        })
    }

    pub fn remote_profile(
        config: impl Into<ConnectionConfig>,
        profile_cfg: profile_auth::RemoteProfileClientConfig,
    ) -> Result<Self> {
        let auth = match profile_cfg.auth {
            profile_auth::RemoteProfileAuthConfig::Anonymous => RemoteAuthMode::Anonymous,
            profile_auth::RemoteProfileAuthConfig::StaticToken(token) => {
                if token.trim().is_empty() {
                    return Err(anyhow!("remote profile token must not be empty"));
                }
                RemoteAuthMode::ProfileToken(token)
            }
            profile_auth::RemoteProfileAuthConfig::Session {
                home_dir,
                mode,
                store,
                key,
                credential,
            } => {
                if credential.trim().is_empty() {
                    return Err(anyhow!("remote profile session must not be empty"));
                }
                let store = store
                    .unwrap_or_else(|| session_store::ProfileSessionStore::open(home_dir, mode));
                RemoteAuthMode::ProfileSession {
                    store,
                    key,
                    credential,
                }
            }
        };
        let http = reqwest::Client::builder()
            .connect_timeout(profile_cfg.network.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("failed to build remote profile control client")?;
        let base_url = profile_cfg.origin.canonical.clone();
        Ok(Self {
            config: config.into(),
            http,
            remote: Some(RemoteConnection {
                profile_name: Some(profile_cfg.profile_name),
                origin: profile_cfg.origin,
                base_url,
                auth,
                lan_http_confirmed: profile_cfg.lan_http_confirmed,
                resolver: profile_cfg.resolver,
            }),
            network: profile_cfg.network,
            caller_agent_id: None,
        })
    }

    pub fn connection_summary(&self) -> String {
        match &self.remote {
            Some(remote) => match &remote.profile_name {
                Some(name) => format!(
                    "profile {} ({}) auth={}",
                    name,
                    remote.base_url,
                    remote.auth_label()
                ),
                None => format!("remote {} auth={}", remote.base_url, remote.auth_label()),
            },
            None => "local runtime".into(),
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    pub fn profile_name(&self) -> Option<&str> {
        self.remote
            .as_ref()
            .and_then(|remote| remote.profile_name.as_deref())
    }

    pub fn home_dir(&self) -> &Path {
        &self.config.home_dir
    }

    pub fn default_agent_id(&self) -> &str {
        &self.config.default_agent_id
    }

    pub fn remote_base_url(&self) -> Option<&str> {
        self.remote.as_ref().map(|remote| remote.base_url.as_str())
    }

    pub async fn list_agent_entries(&self) -> Result<Vec<AgentListEntry>> {
        self.get_control_json("/agents/list").await
    }

    pub async fn public_agent_roster(&self) -> Result<Vec<AgentListEntry>> {
        let snapshot: crate::wire::AgentRosterSnapshot = self.get_json("/agents/snapshot").await?;
        anyhow::ensure!(
            snapshot.contract_version == 1,
            "unsupported public roster contract version: {}",
            snapshot.contract_version
        );
        Ok(snapshot
            .agents
            .into_iter()
            .map(|entry| entry.agent)
            .collect())
    }

    pub async fn list_agent_entries_for_parent(
        &self,
        parent_agent_id: &str,
    ) -> Result<Vec<AgentListEntry>> {
        self.list_agent_entries_filtered(Some(parent_agent_id), None, false)
            .await
    }

    pub async fn list_agent_entries_filtered(
        &self,
        lineage_parent: Option<&str>,
        supervisor_id: Option<&str>,
        include_all: bool,
    ) -> Result<Vec<AgentListEntry>> {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        if let Some(lineage_parent) = lineage_parent {
            serializer.append_pair("lineage_parent", lineage_parent);
        }
        if let Some(supervisor_id) = supervisor_id {
            serializer.append_pair("supervisor_id", supervisor_id);
        }
        if include_all {
            serializer.append_pair("all", "true");
        }
        let query = serializer.finish();
        let path = if query.is_empty() {
            "/agents/list".to_string()
        } else {
            format!("/agents/list?{query}")
        };
        self.get_control_json(&path).await
    }

    pub async fn operator_agent_tree(&self) -> Result<AgentTreeProjection> {
        self.get_control_json("/control/agents/tree").await
    }

    pub async fn agent_detail(&self, agent_id: &str) -> Result<AgentDetail> {
        self.get_control_json(&format!("/control/agents/{agent_id}/detail"))
            .await
    }

    pub async fn fetch_models(&self) -> Result<ModelsResponse> {
        self.get_json("/models").await
    }

    pub async fn model_providers(
        &self,
        operation: Option<holon_domain::MediaOperation>,
        include_unavailable: bool,
    ) -> Result<Value> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(op) = operation {
            let op_str = serde_json::to_value(op)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .ok_or_else(|| anyhow!("failed to serialize media operation"))?;
            query.append_pair("operation", &op_str);
        }
        if include_unavailable {
            query.append_pair("include_unavailable", "true");
        }
        let encoded = query.finish();
        let path = if encoded.is_empty() {
            "/models/providers".to_string()
        } else {
            format!("/models/providers?{encoded}")
        };
        self.get_json(&path).await
    }

    pub async fn provider_models(
        &self,
        provider: &str,
        operation: Option<holon_domain::MediaOperation>,
        include_unavailable: bool,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value> {
        let mut url = reqwest::Url::parse("http://localhost")
            .context("building provider models request path")?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("base URL cannot be a base"))?
            .extend(["models", "providers", provider, "models"]);
        {
            let mut query = url.query_pairs_mut();
            if let Some(op) = operation {
                let op_str = serde_json::to_value(op)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .ok_or_else(|| anyhow!("failed to serialize media operation"))?;
                query.append_pair("operation", &op_str);
            }
            if include_unavailable {
                query.append_pair("include_unavailable", "true");
            }
            if let Some(cursor) = cursor {
                query.append_pair("cursor", cursor);
            }
            if let Some(limit) = limit {
                query.append_pair("limit", &limit.to_string());
            }
        }
        let mut path = url.path().to_string();
        if let Some(q) = url.query() {
            if !q.is_empty() {
                path.push('?');
                path.push_str(q);
            }
        }
        self.get_json(&path).await
    }

    pub async fn list_runtime_credentials(
        &self,
    ) -> Result<Vec<holon_config::CredentialProfileStatus>> {
        #[derive(Deserialize)]
        struct List {
            ok: bool,
            profiles: Vec<holon_config::CredentialProfileStatus>,
        }
        let list: List = self
            .get_control_json("/control/runtime/credentials")
            .await?;
        anyhow::ensure!(list.ok, "runtime credential list request rejected");
        Ok(list.profiles)
    }

    pub async fn set_runtime_credential(
        &self,
        profile: &str,
        request: &crate::wire::SetRuntimeCredentialRequest,
    ) -> Result<crate::wire::RuntimeCredentialMutationResponse> {
        let path = encode_runtime_credential_path(profile)?;
        let response: crate::wire::RuntimeCredentialMutationResponse = self
            .put_control_json(&path, request)
            .await
            .map_err(annotate_ambiguous_credential_mutation)?;
        anyhow::ensure!(
            response.ok && response.reload_generation > 0,
            "credential commit outcome unknown; inspect the remote daemon before retrying"
        );
        Ok(response)
    }

    pub async fn remove_runtime_credential(
        &self,
        profile: &str,
    ) -> Result<crate::wire::RuntimeCredentialMutationResponse> {
        let path = encode_runtime_credential_path(profile)?;
        let response: crate::wire::RuntimeCredentialMutationResponse = self
            .delete_control(&path)
            .await
            .map_err(annotate_ambiguous_credential_mutation)?;
        anyhow::ensure!(
            response.ok && response.reload_generation > 0,
            "credential commit outcome unknown; inspect the remote daemon before retrying"
        );
        Ok(response)
    }

    pub async fn handshake(&self) -> Result<Value> {
        self.get_json("/handshake").await
    }

    pub async fn health(&self) -> Result<()> {
        let _ = self.send(RequestSpec::get("/health"), false).await?;
        Ok(())
    }

    pub async fn auth_method(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Resp {
            mode: String,
        }
        let response: Resp = self.get_json("/auth/method").await?;
        Ok(response.mode)
    }

    pub async fn current_user(&self) -> Result<profile_auth::CurrentUserResponse> {
        self.get_control_json("/auth/session/me").await
    }

    pub async fn configured_default_agent_id(&self) -> Result<Option<String>> {
        let response: Value = self.get_control_json("/").await?;
        Ok(response
            .get("default_agent")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned))
    }

    pub async fn runtime_status(&self) -> Result<RuntimeStatusResponse> {
        self.get_control_json("/control/runtime/status").await
    }

    pub async fn runtime_readiness(&self) -> Result<RuntimeStatusResponse> {
        self.get_control_json("/control/runtime/readiness").await
    }

    pub async fn runtime_config(&self) -> Result<RuntimeConfigReadResponse> {
        self.get_control_json("/control/runtime/config").await
    }

    pub async fn performance_diagnostics(&self) -> Result<PerformanceDiagnosticsSnapshot> {
        self.get_control_json("/control/runtime/performance").await
    }

    pub async fn recent_traces(&self) -> Result<Vec<crate::wire::RecentTraceSummary>> {
        self.get_control_json("/control/runtime/traces").await
    }

    pub async fn recent_trace(&self, trace_id: &str) -> Result<crate::wire::RecentTrace> {
        self.get_control_json(&format!("/control/runtime/traces/{trace_id}"))
            .await
    }

    pub async fn search_recent_traces(
        &self,
        query: &str,
    ) -> Result<Vec<crate::wire::RecentTraceSummary>> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("query", query)
            .finish();
        self.get_control_json(&format!("/control/runtime/traces/search?{query}",))
            .await
    }

    pub async fn update_runtime_config(
        &self,
        request: &RuntimeConfigUpdateRequest,
    ) -> Result<RuntimeConfigUpdateResponse> {
        self.patch_control_json("/control/runtime/config", request)
            .await
    }

    pub async fn migrate_model_config_routes(
        &self,
        write: bool,
    ) -> Result<crate::wire::ModelConfigMigrationReport> {
        self.post_control_json(
            "/control/runtime/config/migrate-model-routes",
            &ModelConfigMigrationRequest { write },
        )
        .await
    }

    #[cfg(unix)]
    pub async fn runtime_readiness_unix_only(&self) -> Result<RuntimeStatusResponse> {
        let body = self
            .send_unix(RequestSpec::get("/api/control/runtime/readiness"), true)
            .await?;
        serde_json::from_slice(&body).with_context(|| {
            "failed to decode response body for GET /control/runtime/readiness over unix socket"
        })
    }

    #[cfg(unix)]
    pub async fn runtime_status_unix_only(&self) -> Result<(RuntimeStatusResponse, Option<Value>)> {
        let body = self
            .send_unix(RequestSpec::get("/api/control/runtime/status"), true)
            .await?;
        let mut response: Value = serde_json::from_slice(&body)
            .context("failed to decode GET /control/runtime/status over unix socket")?;
        // Keep the raw activity separate: the general wire type defaults an
        // omitted quarantine count to zero for older servers.
        let activity = response
            .as_object_mut()
            .and_then(|fields| fields.remove("activity"))
            .filter(|activity| !activity.is_null());
        let status = serde_json::from_value(response)
            .context("invalid response for GET /control/runtime/status over unix socket")?;
        Ok((status, activity))
    }

    pub async fn runtime_shutdown(&self) -> Result<RuntimeShutdownResponse> {
        self.post_control_json("/control/runtime/shutdown", &serde_json::json!({}))
            .await
    }

    /// Full `AgentSummary` read model (`GET /agents/{agent_id}/status?detail=full`).
    ///
    /// Deprecated (#5336): the full read model is unbounded on agents with
    /// large history queues. It keeps returning the complete `AgentSummary`
    /// during the deprecation window and will be removed in a future breaking
    /// release. Use [`LocalClient::agent_status_compact`] plus dedicated
    /// detail queries (`agent_model`, `agent_state_snapshot`, agent tasks,
    /// work items, timers, briefs).
    #[deprecated(
        note = "full agent status is deprecated (#5336); use agent_status_compact plus dedicated detail queries"
    )]
    pub async fn agent_status(&self, agent_id: &str) -> Result<AgentSummary> {
        self.get_json(&format!("/agents/{agent_id}/status?detail=full"))
            .await
    }

    pub async fn agent_model(&self, agent_id: &str) -> Result<AgentModelState> {
        self.get_json(&format!("/agents/{agent_id}/model")).await
    }

    pub async fn agent_status_compact(&self, agent_id: &str) -> Result<SlimAgentDto> {
        self.get_json(&format!("/agents/{agent_id}/status?detail=compact"))
            .await
    }

    /// Full `AgentSummary` read model (`GET /agents/{agent_id}?detail=full`).
    ///
    /// Deprecated (#5336): same deprecation contract as
    /// [`LocalClient::agent_status`]. Use [`LocalClient::get_agent_compact`]
    /// plus dedicated detail queries during the migration.
    #[deprecated(
        note = "full agent read is deprecated (#5336); use get_agent_compact plus dedicated detail queries"
    )]
    pub async fn get_agent(&self, agent_id: &str) -> Result<AgentSummary> {
        self.get_json(&format!("/agents/{agent_id}?detail=full"))
            .await
    }

    pub async fn get_agent_compact(&self, agent_id: &str) -> Result<SlimAgentDto> {
        self.get_json(&format!("/agents/{agent_id}?detail=compact"))
            .await
    }

    pub async fn agent_state_snapshot(&self, agent_id: &str) -> Result<AgentStateSnapshotDto> {
        self.get_json(&format!("/agents/{agent_id}/state")).await
    }

    pub async fn agent_briefs(&self, agent_id: &str, limit: usize) -> Result<Vec<BriefRecord>> {
        self.get_json(&format!("/agents/{agent_id}/briefs?limit={limit}"))
            .await
    }

    pub async fn agent_brief(&self, agent_id: &str, brief_id: &str) -> Result<BriefRecord> {
        self.get_json(&format!("/agents/{agent_id}/briefs/{brief_id}"))
            .await
    }

    pub async fn agent_briefs_batch_get(
        &self,
        agent_id: &str,
        brief_ids: Vec<String>,
    ) -> Result<BatchGetBriefsResponse> {
        self.post_json(
            &format!("/agents/{agent_id}/briefs:batchGet"),
            &BatchGetBriefsRequest { brief_ids },
        )
        .await
    }

    pub async fn agent_transcript(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<TranscriptEntry>> {
        self.get_json(&format!("/agents/{agent_id}/transcript?limit={limit}"))
            .await
    }

    pub async fn timers(&self, agent_id: &str, limit: usize) -> Result<Vec<TimerRecord>> {
        self.get_json(&format!("/agents/{agent_id}/timers?limit={limit}"))
            .await
    }

    pub async fn timer(&self, agent_id: &str, timer_id: &str) -> Result<TimerRecord> {
        self.get_control_json(&format!("/agents/{agent_id}/timers/{timer_id}"))
            .await
    }

    pub async fn create_timer(
        &self,
        agent_id: &str,
        duration_ms: u64,
        interval_ms: Option<u64>,
        summary: Option<String>,
    ) -> Result<TimerRecord> {
        self.create_timer_schedule(
            agent_id,
            Some(duration_ms),
            interval_ms,
            None,
            None,
            summary,
        )
        .await
    }

    pub async fn create_timer_schedule(
        &self,
        agent_id: &str,
        duration_ms: Option<u64>,
        interval_ms: Option<u64>,
        calendar_expression: Option<String>,
        timezone: Option<String>,
        summary: Option<String>,
    ) -> Result<TimerRecord> {
        self.create_timer_with_request(
            agent_id,
            &CreateTimerRequest {
                duration_ms,
                interval_ms,
                calendar_expression,
                timezone,
                title: None,
                instruction: None,
                summary,
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn create_timer_with_request(
        &self,
        agent_id: &str,
        request: &CreateTimerRequest,
    ) -> Result<TimerRecord> {
        self.post_control_json(&format!("/control/agents/{agent_id}/timers"), request)
            .await
    }

    pub async fn cancel_timer(&self, agent_id: &str, timer_id: &str) -> Result<TimerRecord> {
        self.change_timer(agent_id, timer_id, "cancel").await
    }

    pub async fn pause_timer(&self, agent_id: &str, timer_id: &str) -> Result<TimerRecord> {
        self.change_timer(agent_id, timer_id, "pause").await
    }

    pub async fn resume_timer(&self, agent_id: &str, timer_id: &str) -> Result<TimerRecord> {
        self.change_timer(agent_id, timer_id, "resume").await
    }

    pub async fn edit_timer_content(
        &self,
        agent_id: &str,
        timer_id: &str,
        patch: &TimerContentPatch,
    ) -> Result<TimerRecord> {
        self.patch_control_json(
            &format!("/control/agents/{agent_id}/timers/{timer_id}"),
            patch,
        )
        .await
    }

    async fn change_timer(
        &self,
        agent_id: &str,
        timer_id: &str,
        operation: &str,
    ) -> Result<TimerRecord> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/timers/{timer_id}/{operation}"),
            &CancelTimerRequest {
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn agent_transcript_entry(
        &self,
        agent_id: &str,
        entry_id: &str,
    ) -> Result<TranscriptEntry> {
        self.get_json(&format!("/agents/{agent_id}/transcript/{entry_id}"))
            .await
    }

    pub async fn agent_transcript_entries_batch_get(
        &self,
        agent_id: &str,
        entry_ids: Vec<String>,
    ) -> Result<BatchGetTranscriptEntriesResponse> {
        self.post_json(
            &format!("/agents/{agent_id}/transcript:batchGet"),
            &BatchGetTranscriptEntriesRequest { entry_ids },
        )
        .await
    }

    pub async fn agent_tasks(&self, agent_id: &str, limit: usize) -> Result<Vec<TaskRecord>> {
        self.get_json(&format!("/agents/{agent_id}/tasks?limit={limit}"))
            .await
    }

    pub async fn agent_work_items(
        &self,
        agent_id: &str,
        limit: usize,
        filter: &str,
    ) -> Result<serde_json::Value> {
        self.get_json(&format!(
            "/agents/{agent_id}/work-items?limit={limit}&filter={filter}&format=result"
        ))
        .await
    }

    pub async fn work_item(&self, agent_id: &str, work_item_id: &str) -> Result<WorkItemRecord> {
        self.get_json(&format!("/agents/{agent_id}/work-items/{work_item_id}"))
            .await
    }

    pub async fn task_status(&self, agent_id: &str, task_id: &str) -> Result<TaskStatusSnapshot> {
        self.get_json(&format!("/agents/{agent_id}/tasks/{task_id}"))
            .await
    }

    pub async fn task_output(
        &self,
        agent_id: &str,
        task_id: &str,
        block: bool,
        timeout_ms: Option<u64>,
    ) -> Result<TaskOutputResult> {
        let mut path = format!("/agents/{agent_id}/tasks/{task_id}/output?block={block}");
        if let Some(timeout_ms) = timeout_ms {
            path.push_str(&format!("&timeout_ms={timeout_ms}"));
        }
        self.get_json(&path).await
    }

    pub async fn tool_execution(
        &self,
        agent_id: &str,
        tool_execution_id: &str,
    ) -> Result<ToolExecutionRecord> {
        self.get_json(&format!(
            "/agents/{agent_id}/tool-executions/{tool_execution_id}"
        ))
        .await
    }

    pub async fn task_input(
        &self,
        agent_id: &str,
        task_id: &str,
        text: impl Into<String>,
    ) -> Result<TaskInputResult> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/tasks/{task_id}/input"),
            &TaskInputRequest {
                text: text.into(),
                authority_class: Some(AuthorityClass::OperatorInstruction),
                invocation_context: None,
            },
        )
        .await
    }

    pub async fn task_stop(&self, agent_id: &str, task_id: &str) -> Result<TaskStopResult> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/tasks/{task_id}/stop"),
            &TaskStopRequest {
                authority_class: Some(AuthorityClass::OperatorInstruction),
                invocation_context: None,
            },
        )
        .await
    }

    pub async fn control_prompt(
        &self,
        agent_id: &str,
        text: impl Into<String>,
    ) -> Result<ControlPromptResponse> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/prompt"),
            &ControlPromptRequest {
                text: text.into(),
                expected_incarnation: None,
                work_item_id: None,
                attachments: Vec::new(),
                client_request_id: None,
            },
        )
        .await
    }

    pub async fn control_prompt_for_work_item(
        &self,
        agent_id: &str,
        work_item_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<ControlPromptResponse> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/prompt"),
            &ControlPromptRequest {
                text: text.into(),
                expected_incarnation: None,
                work_item_id: Some(work_item_id.into()),
                attachments: Vec::new(),
                client_request_id: None,
            },
        )
        .await
    }

    pub async fn send_agent_message(
        &self,
        agent_id: &str,
        request: &crate::wire::ControlAgentSendMessageRequest,
    ) -> Result<holon_domain::AgentMessageDeliveryReceipt> {
        self.post_control_json(&format!("/control/agents/{agent_id}/send-message"), request)
            .await
    }

    pub async fn invoke_agent(
        &self,
        agent_id: &str,
        request: &crate::wire::ControlAgentInvokeRequest,
    ) -> Result<holon_domain::AgentInvocationReceipt> {
        self.post_control_json(&format!("/control/agents/{agent_id}/invoke"), request)
            .await
    }

    pub async fn enqueue_agent_followup(
        &self,
        agent_id: &str,
        request: &crate::wire::ControlAgentEnqueueRequest,
    ) -> Result<holon_domain::EnqueueResult> {
        self.post_control_json(&format!("/control/agents/{agent_id}/enqueue"), request)
            .await
    }

    pub async fn abort_current_run(&self, agent_id: &str, run_id: Option<String>) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/current-run/abort"),
            &crate::wire::AbortCurrentRunRequest {
                run_id,
                mode: Some("stop_after_abort".into()),
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn control_agent(
        &self,
        agent_id: &str,
        action: holon_domain::ControlAction,
    ) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/control"),
            &crate::wire::ControlRequest {
                action,
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn delete_agent(
        &self,
        agent_id: &str,
        cascade_supervised_children: bool,
    ) -> Result<AgentDeletionResponse> {
        self.delete_agent_with_archive(agent_id, cascade_supervised_children, false)
            .await
    }

    pub async fn delete_agent_with_archive(
        &self,
        agent_id: &str,
        cascade_supervised_children: bool,
        archive: bool,
    ) -> Result<AgentDeletionResponse> {
        self.delete_control_json(
            &format!("/control/agents/{agent_id}"),
            &DeleteAgentRequest {
                cascade_supervised_children,
                archive,
                expected_incarnation: None,
                ..Default::default()
            },
        )
        .await
    }

    /// Shared safe cleanup admission (#4770, #5526): the same runtime target
    /// validation, independent evidence cross-check, persistent job, and
    /// idempotency as the `DeleteAgent` tool entry, authorized by control-plane
    /// authentication without requiring a supervision relationship.
    pub async fn delete_agent_supervised(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
    ) -> Result<AgentDeletionResponse> {
        self.delete_control_json(
            &format!("/control/agents/{agent_id}"),
            &DeleteAgentRequest {
                cascade_supervised_children: false,
                archive: false,
                expected_incarnation: Some(expected_incarnation),
                ..Default::default()
            },
        )
        .await
    }

    /// Read-only preview for explicit control-plane force delete (#5575).
    /// Never writes, fences, or wakes the target runtime.
    pub async fn preview_force_delete_agent(
        &self,
        agent_id: &str,
        expected_incarnation: Option<u64>,
        cascade_supervised_children: bool,
        no_archive: bool,
    ) -> Result<wire::ForceDeletePreviewResponse> {
        self.delete_control_json(
            &format!("/control/agents/{agent_id}"),
            &DeleteAgentRequest {
                cascade_supervised_children,
                expected_incarnation,
                force: true,
                dry_run: true,
                no_archive,
                ..Default::default()
            },
        )
        .await
    }

    /// Execute explicit control-plane force delete for a currently supervised
    /// private ephemeral child (#5575).
    pub async fn force_delete_agent(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        reason: String,
        cascade_supervised_children: bool,
        no_archive: bool,
        confirmation_token: Option<String>,
    ) -> Result<AgentDeletionResponse> {
        self.delete_control_json(
            &format!("/control/agents/{agent_id}"),
            &DeleteAgentRequest {
                cascade_supervised_children,
                expected_incarnation: Some(expected_incarnation),
                force: true,
                dry_run: false,
                reason: Some(reason),
                confirm: true,
                confirmation_token,
                no_archive,
                ..Default::default()
            },
        )
        .await
    }

    /// Read a durable deletion record by `deletion_id` (including force-delete
    /// audit, terminal status, recovery decisions, and resource counts) (#5575).
    pub async fn get_agent_deletion_record(
        &self,
        deletion_id: &str,
    ) -> Result<wire::AgentDeletionRecordResponse> {
        anyhow::ensure!(!deletion_id.is_empty(), "invalid deletion id");
        let mut url = reqwest::Url::parse("http://localhost")
            .context("building agent deletion record request path")?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("base URL cannot be a base"))?
            .extend(["control", "agent-deletions", deletion_id]);
        self.get_control_json(url.path()).await
    }

    /// Read-only safe cleanup preflight for an explicit target and incarnation
    /// (#5526). Never writes, fences, or wakes the target runtime.
    pub async fn preflight_agent_cleanup(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
    ) -> Result<wire::AgentCleanupPreflightResponse> {
        self.get_control_json(&format!(
            "/control/agents/{agent_id}/cleanup-preflight?expected_incarnation={expected_incarnation}"
        ))
        .await
    }

    pub async fn get_agent_deletion_status(
        &self,
        agent_id: &str,
    ) -> Result<AgentDeletionStatusResponse> {
        self.get_control_json(&format!("/control/agents/{agent_id}/delete-status"))
            .await
    }

    /// List deletion jobs parked in `needs_attention` (#4711).
    pub async fn list_agent_deletions_needing_attention(
        &self,
    ) -> Result<AgentDeletionListResponse> {
        self.get_control_json("/control/agent-deletions?status=needs_attention")
            .await
    }

    /// List force-delete jobs parked in the terminal `quarantined` state.
    pub async fn list_agent_deletions_quarantined(&self) -> Result<AgentDeletionListResponse> {
        self.get_control_json("/control/agent-deletions?status=quarantined")
            .await
    }

    pub async fn deletion_resources(
        &self,
        original: Option<(&str, u64)>,
    ) -> Result<Vec<wire::DeletionResource>> {
        self.deletion_resources_filtered(original, false, None)
            .await
    }

    pub async fn deletion_resources_filtered(
        &self,
        original: Option<(&str, u64)>,
        include_incomplete: bool,
        execution_root_id: Option<&str>,
    ) -> Result<Vec<wire::DeletionResource>> {
        self.get_control_json(&deletion_resources_path_filtered(
            original,
            include_incomplete,
            execution_root_id,
        )?)
        .await
    }

    pub async fn preflight_deletion_policy_migration(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        deletion_id: &str,
        target_policy_version: Option<u32>,
    ) -> Result<wire::DeletionPolicyMigrationPreflightResponse> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        anyhow::ensure!(!deletion_id.trim().is_empty(), "invalid deletion id");
        let mut encoded = url::form_urlencoded::Serializer::new(String::new());
        encoded.append_pair("expected_incarnation", &expected_incarnation.to_string());
        encoded.append_pair("deletion_id", deletion_id);
        if let Some(target) = target_policy_version {
            encoded.append_pair("target_policy_version", &target.to_string());
        }
        let query = encoded.finish();
        self.get_control_json(&format!(
            "/control/agents/{agent_id}/deletion/migrate-policy-preflight?{query}"
        ))
        .await
    }

    pub async fn retry_deletion_resource(
        &self,
        request: &wire::RetryDeletionResource,
    ) -> Result<Value> {
        self.post_control_json("/control/agent-deletions/resources", request)
            .await
    }

    /// Operator-scoped resolution for a stopped deletion job.
    pub async fn resolve_agent_deletion(
        &self,
        agent_id: &str,
        decision: holon_domain::AgentDeletionResolution,
    ) -> Result<AgentDeletionResolveResponse> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/deletion/resolve"),
            &ResolveAgentDeletionRequest { decision },
        )
        .await
    }

    /// Read-only dry-run inspection for historical deletion limbo.
    pub async fn inspect_agent_deletion_repair(
        &self,
        agent_id: &str,
    ) -> Result<holon_domain::AgentDeletionRepairResponse> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        self.get_control_json(&format!("/control/agents/{agent_id}/deletion/repair"))
            .await
    }

    /// Explicit repair/reconcile. Defaults to dry-run unless `request.apply`.
    pub async fn apply_agent_deletion_repair(
        &self,
        agent_id: &str,
        request: &holon_domain::AgentDeletionRepairRequest,
    ) -> Result<holon_domain::AgentDeletionRepairResponse> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        self.post_control_json(
            &format!("/control/agents/{agent_id}/deletion/repair"),
            request,
        )
        .await
    }

    pub async fn retry_constructor_quarantine(&self, agent_id: &str) -> Result<Value> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        self.post_control_json(&format!("/control/agents/{agent_id}/quarantine/retry"), &())
            .await
    }

    pub async fn queue_dispositions(
        &self,
        agent_id: &str,
        query: &wire::QueueDispositionsQuery,
    ) -> Result<wire::QueueDispositionsPage> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        let mut encoded = url::form_urlencoded::Serializer::new(String::new());
        if let Some(disposition) = query.disposition {
            encoded.append_pair("disposition", disposition.as_str());
        }
        if query.include_acknowledged {
            encoded.append_pair("include_acknowledged", "true");
        }
        if let Some(cursor) = &query.cursor {
            encoded.append_pair("cursor", cursor);
        }
        if let Some(limit) = query.limit {
            encoded.append_pair("limit", &limit.to_string());
        }
        let query = encoded.finish();
        self.get_control_json(&format!(
            "/control/agents/{agent_id}/queue/dispositions?{query}"
        ))
        .await
    }

    pub async fn acknowledge_queue_dead_letter(
        &self,
        agent_id: &str,
        message_id: &str,
        identity_incarnation: u64,
    ) -> Result<()> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        anyhow::ensure!(
            !matches!(message_id, "" | "." | ".."),
            "invalid dead-letter message ID"
        );
        let mut url = reqwest::Url::parse("http://localhost")?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("failed to build dead-letter path"))?
            .extend([
                "control",
                "agents",
                agent_id,
                "queue",
                "dead-letters",
                message_id,
                "ack",
            ]);
        let path = api_path(url.path());
        self.send(
            RequestSpec::post_json(
                &path,
                &wire::AckDeadLetterRequest {
                    identity_incarnation,
                },
            )?,
            true,
        )
        .await?;
        Ok(())
    }

    /// Pending-queue diagnostics: dispatch-ordered metadata page.
    pub async fn queue_messages(
        &self,
        agent_id: &str,
        query: &wire::QueueMessagesQuery,
    ) -> Result<wire::QueueMessagesPage> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        let mut encoded = url::form_urlencoded::Serializer::new(String::new());
        if let Some(priority) = query.priority.as_ref() {
            if let Ok(value) = serde_json::to_value(priority) {
                if let Some(priority) = value.as_str() {
                    encoded.append_pair("priority", priority);
                }
            }
        }
        if let Some(origin_kind) = &query.origin_kind {
            encoded.append_pair("origin_kind", origin_kind);
        }
        if let Some(created_before) = &query.created_before {
            encoded.append_pair("created_before", created_before);
        }
        if let Some(cursor) = &query.cursor {
            encoded.append_pair("cursor", cursor);
        }
        if let Some(limit) = query.limit {
            encoded.append_pair("limit", &limit.to_string());
        }
        let query = encoded.finish();
        self.get_control_json(&format!("/agents/{agent_id}/queue/messages?{query}"))
            .await
    }

    /// Pending-queue diagnostics for one entry.
    pub async fn inspect_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<wire::QueueMessageInspection> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        anyhow::ensure!(
            !matches!(message_id, "" | "." | ".."),
            "invalid queue message ID"
        );
        self.get_control_json(&format!("/agents/{agent_id}/queue/messages/{message_id}"))
            .await
    }

    /// Promote one pending entry to the head of the `next` class. Idempotent.
    pub async fn promote_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<wire::PromoteQueueMessageResponse> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        anyhow::ensure!(
            !matches!(message_id, "" | "." | ".."),
            "invalid queue message ID"
        );
        self.post_control_json(
            &format!("/agents/{agent_id}/queue/messages/{message_id}/promote"),
            &serde_json::json!({}),
        )
        .await
    }

    /// Request safe-point injection of a queued message into the open turn.
    pub async fn inject_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
        request: &wire::InjectQueueMessageRequest,
    ) -> Result<wire::InjectQueueMessageResponse> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        anyhow::ensure!(
            !matches!(message_id, "" | "." | ".."),
            "invalid queue message ID"
        );
        self.post_control_json(
            &format!("/agents/{agent_id}/queue/messages/{message_id}/inject"),
            request,
        )
        .await
    }

    /// Discard one pending entry. Requires an explicit reason.
    pub async fn discard_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
        request: &wire::DiscardQueueMessageRequest,
    ) -> Result<wire::DiscardQueueMessageResponse> {
        holon_domain::ids::validate_agent_id_format(agent_id)?;
        anyhow::ensure!(
            !matches!(message_id, "" | "." | ".."),
            "invalid queue message ID"
        );
        self.post_control_json(
            &format!("/agents/{agent_id}/queue/messages/{message_id}/discard"),
            request,
        )
        .await
    }

    pub async fn create_agent(&self, agent_id: &str) -> Result<Value> {
        self.create_agent_with_template(agent_id, None).await
    }

    pub async fn create_agent_with_template(
        &self,
        agent_id: &str,
        template: Option<String>,
    ) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/create"),
            &CreateAgentRequest {
                authority_class: Some(AuthorityClass::OperatorInstruction),
                name: None,
                template,
                execution_driver: None,
                acp_model: None,
                initial_response_language: None,
            },
        )
        .await
    }

    pub async fn repair_agent(&self, agent_id: &str) -> Result<RepairAgentResponse> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/repair"),
            &serde_json::json!({}),
        )
        .await
    }

    pub async fn get_job(&self, job_id: &str) -> Result<serde_json::Value> {
        self.get_json(&format!("/jobs/{job_id}")).await
    }

    /// Poll an `agent.bootstrap` job until it reaches a terminal state and
    /// return the final agent detail. `None` when the job disappears (for
    /// example after a daemon restart); the durable bootstrap record remains
    /// the source of truth in that case.
    pub async fn wait_for_agent_bootstrap_job(
        &self,
        agent_id: &str,
        job_id: &str,
    ) -> Result<Option<AgentDetail>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        loop {
            let payload = match self.get_job(job_id).await {
                Ok(payload) => payload,
                Err(_) => return Ok(None),
            };
            let status = payload["job"]["status"].as_str().unwrap_or("unknown");
            if status == "completed" || status == "failed" {
                return self.agent_detail(agent_id).await.map(Some);
            }
            if std::time::Instant::now() >= deadline {
                return self.agent_detail(agent_id).await.map(Some);
            }
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
    }

    /// Rename an active agent's display name; the agent id stays permanent.
    /// Typed errors flow through `decode_or_error`.
    pub async fn rename_agent(&self, agent_id: &str, name: &str) -> Result<AgentDetail> {
        self.patch_control_json(
            &format!("/control/agents/{agent_id}/name"),
            &RenameAgentRequest {
                name: name.to_string(),
            },
        )
        .await
    }

    /// Promote a supervised subagent in place to an independent persistent agent.
    /// Typed errors flow through `decode_or_error`.
    pub async fn promote_agent(
        &self,
        agent_id: &str,
        request: &PromoteAgentRequest,
    ) -> Result<PromoteAgentResponse> {
        self.post_control_json(&format!("/control/agents/{agent_id}/promote"), request)
            .await
    }

    pub async fn list_workspaces(
        &self,
        view: WorkspaceListView<'_>,
    ) -> Result<wire::WorkspaceListResponse> {
        let path = "/control/workspaces";
        let path = match view {
            WorkspaceListView::Caller => path.to_owned(),
            WorkspaceListView::Agent(agent) => {
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("agent", agent)
                    .finish();
                format!("{path}?{query}")
            }
            WorkspaceListView::All => format!("{path}?all=true"),
        };
        self.get_control_json(&path).await
    }

    pub async fn attach_workspace(
        &self,
        agent_id: &str,
        path: impl Into<String>,
    ) -> Result<WorkspaceAttachResponse> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/workspace/attach"),
            &AttachWorkspaceRequest {
                path: path.into(),
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn repair_workspace(&self, path: String) -> Result<WorkspaceRepairResponse> {
        self.post_control_json(
            "/control/workspaces/repair",
            &RepairWorkspaceRequest { path },
        )
        .await
    }

    pub async fn exit_workspace(&self, agent_id: &str) -> Result<WorkspaceExitResponse> {
        self.exit_workspace_with_recovery_confirmation(agent_id, false)
            .await
    }

    pub async fn exit_workspace_with_recovery_confirmation(
        &self,
        agent_id: &str,
        confirm_agent_home_recovery: bool,
    ) -> Result<WorkspaceExitResponse> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/workspace/exit"),
            &ExitWorkspaceRequest {
                authority_class: Some(AuthorityClass::OperatorInstruction),
                confirm_agent_home_recovery,
            },
        )
        .await
    }

    pub async fn detach_workspace(
        &self,
        agent_id: &str,
        workspace_id: impl Into<String>,
    ) -> Result<WorkspaceDetachResponse> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/workspace/detach"),
            &DetachWorkspaceRequest {
                workspace_id: workspace_id.into(),
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn reconcile_workspace_roots(
        &self,
        workspace_id: &str,
        apply: bool,
    ) -> Result<holon_domain::WorkspaceReconcileReport> {
        // Only a workspace ID, never a path or a URL fragment.
        anyhow::ensure!(
            !workspace_id.is_empty()
                && workspace_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')),
            "an exact workspace ID is required"
        );
        self.post_control_json(
            &format!("/control/workspaces/{workspace_id}/reconcile"),
            &holon_domain::WorkspaceReconcileRequest { apply },
        )
        .await
    }

    /// Read the target agent's workspace state (control-plane parity with the
    /// `GetWorkspaceState` built-in tool).
    pub async fn workspace_state(
        &self,
        agent_id: &str,
    ) -> Result<holon_domain::WorkspaceStateResult> {
        self.workspace_state_with_options(agent_id, holon_domain::WorkspaceStateOptions::default())
            .await
    }

    /// Read the target agent's workspace state with explicit tombstones, live
    /// `git status`, or display-cache refresh options.
    pub async fn workspace_state_with_options(
        &self,
        agent_id: &str,
        options: holon_domain::WorkspaceStateOptions,
    ) -> Result<holon_domain::WorkspaceStateResult> {
        let mut query = Vec::new();
        if options.include_removed {
            query.push("include_removed=true");
        }
        if options.include_git_status {
            query.push("include_git_status=true");
        }
        if options.refresh {
            query.push("refresh=true");
        }
        let path = if query.is_empty() {
            format!("/control/agents/{agent_id}/workspace/state")
        } else {
            format!(
                "/control/agents/{agent_id}/workspace/state?{}",
                query.join("&")
            )
        };
        self.get_control_json(&path).await
    }

    /// Classify the server's workspace write-exclusivity semantics from
    /// explicit capability proof rather than assuming non-exclusive support
    /// when capability metadata is absent (#5844).
    pub fn classify_workspace_server_semantics(
        status: Option<&RuntimeStatusResponse>,
        state: Option<&holon_domain::WorkspaceStateResult>,
    ) -> holon_domain::WorkspaceServerSemantics {
        if let Some(status) = status {
            if let Some(caps) = status.workspace_capabilities {
                return if caps.non_exclusive_write {
                    holon_domain::WorkspaceServerSemantics::NonExclusiveMultiWriter
                } else {
                    holon_domain::WorkspaceServerSemantics::LegacyExclusive
                };
            }
        }
        if let Some(state) = state {
            return state.server_semantics();
        }
        holon_domain::WorkspaceServerSemantics::Unknown
    }

    /// Probe the server's read-only `/api/control/runtime/status` endpoint to
    /// determine whether it proves non-exclusive multi-writer workspace
    /// semantics.
    pub async fn probe_workspace_server_semantics(
        &self,
    ) -> Result<holon_domain::WorkspaceServerSemantics> {
        let status = self.runtime_status().await?;
        Ok(status.workspace_server_semantics())
    }

    /// Verify via read-only `/api/control/runtime/status` (with read-only
    /// `/api/control/agents/{agent_id}/workspace/state` fallback when daemon
    /// service metadata is unavailable, e.g. embedded HTTP servers) that the
    /// target server explicitly proves
    /// `workspace_capabilities.non_exclusive_write == true` before attempting a
    /// shared/non-exclusive write request.
    ///
    /// Fails closed with zero mutation side effects when talking to an older
    /// server lacking capability proof.
    pub async fn verify_non_exclusive_write_capability(&self) -> Result<()> {
        let status = self.runtime_status().await.map_err(|error| {
            anyhow!(
                "cannot verify server non-exclusive workspace capability via GET /api/control/runtime/status: {error:#}; \
                 refusing to automatically attempt shared write against an unproven server without side effects"
            )
        })?;
        Self::ensure_non_exclusive_write_semantics(
            status.workspace_server_semantics(),
            "/api/control/runtime/status",
        )
    }

    async fn verify_non_exclusive_write_capability_for_agent(&self, agent_id: &str) -> Result<()> {
        match self.runtime_status().await {
            Ok(status) => Self::ensure_non_exclusive_write_semantics(
                status.workspace_server_semantics(),
                "/api/control/runtime/status",
            ),
            Err(status_error) => match self.workspace_state(agent_id).await {
                Ok(state) => Self::ensure_non_exclusive_write_semantics(
                    state.server_semantics(),
                    &format!("/api/control/agents/{agent_id}/workspace/state"),
                ),
                Err(_) => Err(anyhow!(
                    "cannot verify server non-exclusive workspace capability via GET /api/control/runtime/status ({status_error:#}) \
                     or GET /api/control/agents/{agent_id}/workspace/state; \
                     refusing to automatically attempt shared write against an unproven server without side effects"
                )),
            },
        }
    }

    fn ensure_non_exclusive_write_semantics(
        semantics: holon_domain::WorkspaceServerSemantics,
        probe_path: &str,
    ) -> Result<()> {
        match semantics {
            holon_domain::WorkspaceServerSemantics::NonExclusiveMultiWriter => Ok(()),
            holon_domain::WorkspaceServerSemantics::LegacyExclusive => Err(anyhow!(
                "server reports legacy exclusive workspace semantics (`workspace_capabilities.non_exclusive_write` is not proven true in {probe_path}); \
                 refusing to automatically attempt shared write without side effects — upgrade the server or use a separate worktree"
            )),
            holon_domain::WorkspaceServerSemantics::Unknown => Err(anyhow!(
                "server lacks non-exclusive workspace capability proof (`workspace_capabilities` missing in {probe_path}; \
                 semantics are legacy or unknown); refusing to automatically attempt shared write without side effects — upgrade the server or use a separate worktree"
            )),
        }
    }

    /// Switch the target agent's active workspace projection (control-plane
    /// parity with the `SwitchWorkspace` built-in tool).
    ///
    /// When the caller requests non-exclusive/shared write (`intent: write` or
    /// `exclusive: false`, or omits `intent`/`access_mode`), verifies server
    /// capability proof first via a read-only probe so a new client never
    /// automatically attempts a shared write against an older server.
    pub async fn switch_workspace(
        &self,
        agent_id: &str,
        request: SwitchWorkspaceRequest,
    ) -> Result<holon_domain::SwitchWorkspaceResult> {
        let strictly_read_only = (request.intent == Some(holon_domain::WorkspaceUsageIntent::Read)
            && request.access_mode
                != Some(holon_domain::execution_types::WorkspaceAccessMode::ExclusiveWrite))
            || (request.intent.is_none()
                && request.access_mode
                    == Some(holon_domain::execution_types::WorkspaceAccessMode::SharedRead));
        let requires_non_exclusive_proof = !strictly_read_only || request.exclusive == Some(false);
        if requires_non_exclusive_proof {
            self.verify_non_exclusive_write_capability_for_agent(agent_id)
                .await?;
        }
        self.post_control_json(
            &format!("/control/agents/{agent_id}/workspace/switch"),
            &request,
        )
        .await
    }

    /// Read the target agent's managed worktree summary (read-only route).
    pub async fn worktree_summary(&self, agent_id: &str) -> Result<WorktreeSummaryResponse> {
        // The summary route is remote-access authenticated; it accepts the
        // same control credential the CLI already carries, so reuse the
        // control-authenticated send path.
        self.get_control_json(&format!("/agents/{agent_id}/worktree-summary"))
            .await
    }

    /// Create (or reuse) a managed worktree for the target agent
    /// (control-plane parity with the `CreateWorktree` built-in tool).
    pub async fn create_worktree(
        &self,
        agent_id: &str,
        request: CreateWorktreeRequest,
    ) -> Result<holon_domain::CreateWorktreeResult> {
        self.post_control_json(&format!("/control/agents/{agent_id}/worktrees"), &request)
            .await
    }

    /// Remove a registered worktree for the target agent (control-plane parity
    /// with the `RemoveWorktree` built-in tool).
    pub async fn remove_worktree(
        &self,
        agent_id: &str,
        request: RemoveWorktreeRequest,
    ) -> Result<holon_domain::RemoveWorktreeResult> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/worktrees/remove"),
            &request,
        )
        .await
    }

    pub async fn debug_prompt(
        &self,
        agent_id: &str,
        text: impl Into<String>,
        authority_class: AuthorityClass,
    ) -> Result<String> {
        let response: DebugPromptResponse = self
            .post_control_json(
                &format!("/control/agents/{agent_id}/debug-prompt"),
                &DebugPromptRequest {
                    text: text.into(),
                    authority_class: Some(authority_class),
                    manifest: None,
                    budget: None,
                },
            )
            .await?;
        Ok(response.dump)
    }

    pub async fn debug_prompt_with_options(
        &self,
        agent_id: &str,
        request: &DebugPromptRequest,
    ) -> Result<Value> {
        self.post_control_json(&format!("/control/agents/{agent_id}/debug-prompt"), request)
            .await
    }

    pub async fn agent_timezone(&self, agent_id: &str) -> Result<Value> {
        self.get_control_json(&format!("/control/agents/{agent_id}/timezone"))
            .await
    }

    pub async fn set_agent_timezone(&self, agent_id: &str, timezone: String) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/timezone"),
            &crate::wire::SetAgentTimezoneRequest {
                timezone,
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn clear_agent_timezone(&self, agent_id: &str) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/timezone/clear"),
            &crate::wire::ClearAgentTimezoneRequest {
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn set_agent_model_override(
        &self,
        agent_id: &str,
        model: impl Into<String>,
        reasoning_effort: Option<String>,
        service_tier: Option<holon_domain::model_values::ServiceTier>,
    ) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/model"),
            &SetAgentModelRequest {
                model: model.into(),
                reasoning_effort,
                service_tier,
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn clear_agent_model_override(&self, agent_id: &str) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/model/clear"),
            &ClearAgentModelRequest {
                authority_class: Some(AuthorityClass::OperatorInstruction),
            },
        )
        .await
    }

    pub async fn set_agent_acp_model(
        &self,
        agent_id: &str,
        model_id: Option<String>,
        thinking_level: Option<String>,
    ) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/acp-model"),
            &crate::wire::SetAgentAcpModelRequest::Set {
                model_id,
                thinking_level,
            },
        )
        .await
    }

    pub async fn clear_agent_acp_model(
        &self,
        agent_id: &str,
        target: Option<crate::wire::AcpModelClearTarget>,
    ) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/acp-model"),
            &crate::wire::SetAgentAcpModelRequest::Clear { target },
        )
        .await
    }

    pub async fn refresh_agent_acp_models(&self, agent_id: &str) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/acp-model/refresh"),
            &serde_json::json!({}),
        )
        .await
    }

    pub async fn list_skills(&self, agent_id: &str) -> Result<Value> {
        let path = api_path(&format!("/agents/{}/skills", agent_id));
        let body = self.send(RequestSpec::get(&path), false).await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for GET {}", path))
    }

    pub async fn skills_catalog(&self) -> Result<Value> {
        let path = api_path("/skills/catalog");
        let body = self.send(RequestSpec::get(&path), false).await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for GET {}", path))
    }

    pub async fn templates_catalog(&self) -> Result<Value> {
        let path = api_path("/templates/catalog");
        let body = self.send(RequestSpec::get(&path), false).await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for GET {}", path))
    }

    pub async fn install_template(&self, github_url: impl Into<String>) -> Result<Value> {
        self.post_control_json(
            "/control/templates/install",
            &holon_domain::InstallTemplateRequest {
                github_url: github_url.into(),
            },
        )
        .await
    }

    pub async fn remove_template(&self, template_id: &str) -> Result<Value> {
        self.post_control_json(
            "/control/templates/remove",
            &holon_domain::RemoveTemplateRequest {
                template_id: template_id.to_string(),
            },
        )
        .await
    }

    pub async fn sync_template_remote_sources(&self) -> Result<Value> {
        self.post_json(
            "/templates/remote-sources/sync",
            &holon_domain::SyncTemplateRemoteSourcesRequest {
                source_id: None,
                force: false,
            },
        )
        .await
    }

    pub async fn add_skill(&self, kind: holon_domain::SkillInstallKind) -> Result<Value> {
        self.post_control_json(
            "/skills/catalog/add",
            &holon_domain::AddSkillRequest { kind },
        )
        .await
    }

    pub async fn remove_skill(&self, name: &str) -> Result<Value> {
        self.post_control_json(
            "/skills/catalog/remove",
            &holon_domain::RemoveSkillRequest {
                name: name.to_string(),
            },
        )
        .await
    }

    pub async fn enable_skill(
        &self,
        agent_id: &str,
        name: &str,
        mode: holon_domain::SkillInstallMode,
    ) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/skills/enable"),
            &holon_domain::EnableSkillRequest {
                name: name.to_string(),
                mode,
            },
        )
        .await
    }

    pub async fn disable_skill(&self, agent_id: &str, name: &str) -> Result<Value> {
        self.post_control_json(
            &format!("/control/agents/{agent_id}/skills/disable"),
            &holon_domain::DisableSkillRequest {
                name: name.to_string(),
            },
        )
        .await
    }

    pub async fn stream_agent_events(
        &self,
        agent_id: &str,
        request: EventStreamRequest,
    ) -> Result<LocalEventStream> {
        let path = event_stream_path(agent_id, &request)?;
        self.open_read_stream(&path, true).await
    }

    pub async fn stream_read_path(&self, path: &str) -> Result<LocalEventStream> {
        self.open_read_stream(&api_path(path), false).await
    }

    async fn open_read_stream(
        &self,
        path: &str,
        runtime_contract: bool,
    ) -> Result<LocalEventStream> {
        #[cfg(unix)]
        if self.remote.is_none() && self.config.socket_path.exists() {
            let stream = match tokio::time::timeout(
                self.network.connect_timeout,
                self.stream_unix_events(path, false, runtime_contract),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(anyhow!("timed out opening event stream {}", path)),
            }?;
            let contract_version = stream.contract_version;
            return Ok(LocalEventStream {
                transport: EventStreamTransport::Unix(stream),
                frame_buffer: Vec::new(),
                idle_timeout: self.network.stream_idle_timeout,
                contract_version,
            });
        }

        self.stream_http_events(path, self.remote.is_some(), runtime_contract)
            .await
    }

    pub async fn agent_events_page(
        &self,
        agent_id: &str,
        request: EventPageRequest,
    ) -> Result<EventPageResponse> {
        let path = event_page_path(agent_id, &request)?;
        self.get_json(&path).await
    }

    pub async fn agent_message(&self, agent_id: &str, message_id: &str) -> Result<MessageEnvelope> {
        self.get_json(&format!("/agents/{agent_id}/messages/{message_id}"))
            .await
    }

    pub async fn agent_messages_batch_get(
        &self,
        agent_id: &str,
        message_ids: Vec<String>,
    ) -> Result<BatchGetMessagesResponse> {
        self.post_json(
            &format!("/agents/{agent_id}/messages:batchGet"),
            &BatchGetMessagesRequest { message_ids },
        )
        .await
    }

    /// Read-only memory search via `POST /api/search`.
    pub async fn search_memory<B: Serialize>(&self, request: &B) -> Result<Value> {
        self.post_control_json("/search", request).await
    }

    /// Read-only memory source fetch via `POST /api/memory/get`.
    pub async fn get_memory<B: Serialize>(&self, request: &B) -> Result<Value> {
        self.post_control_json("/memory/get", request).await
    }

    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let path = api_path(path);
        let body = self.send(RequestSpec::get(&path), false).await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for GET {}", path))
    }

    pub async fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
    ) -> Result<T> {
        let path = api_path(path);
        let body = self
            .send(RequestSpec::post_json(&path, payload)?, false)
            .await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for POST {}", path))
    }

    pub async fn get_control_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let path = api_path(path);
        let body = self.send(RequestSpec::get(&path), true).await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for GET {}", path))
    }

    pub async fn post_control_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
    ) -> Result<T> {
        let path = api_path(path);
        let body = self
            .send(RequestSpec::post_json(&path, payload)?, true)
            .await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for POST {}", path))
    }

    /// POST a control-plane connector tool call (`tools/call`) with an
    /// operation-scoped wait policy and delivery-phase error classification.
    ///
    /// - When `timeout` is `None`, waits for the first response byte without
    ///   the ordinary 10s/30s `read_idle_timeout`, relying on the server's
    ///   connector `request_timeout_ms`.
    /// - When `timeout` is `Some(limit)`, bounds this call only without
    ///   changing the client's default network policy.
    /// - Failures before the request is completely written and flushed return
    ///   [`ControlRequestError`] with code `control_request_not_sent`.
    /// - Client timeouts, unexpected EOF, or connection/read errors after the
    ///   request is written and flushed return [`ControlRequestError`] with
    ///   code `connector_call_result_unknown`.
    /// - Valid non-2xx HTTP responses preserve [`LocalHttpError`].
    pub async fn post_connector_call_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
        timeout: Option<Duration>,
    ) -> Result<T> {
        let normalized_path = api_path(path);
        let budget = timeout
            .map(|limit| ConnectorCallBudget::start_for_path(&normalized_path, limit))
            .transpose()?;
        self.post_connector_call_json_with_budget(path, payload, budget)
            .await
    }

    /// Variant of [`Self::post_connector_call_json`] that accepts a pre-started
    /// [`ConnectorCallBudget`] so preparation steps (such as default-agent
    /// resolution) and the tool-call POST share one absolute deadline.
    pub async fn post_connector_call_json_with_budget<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
        budget: Option<ConnectorCallBudget>,
    ) -> Result<T> {
        let path = api_path(path);
        if !path.starts_with("/api/") || !path.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ControlRequestError::not_sent(
                &path,
                format!("invalid connector call request path {path:?}"),
            )
            .into());
        }
        let request = RequestSpec::post_json(&path, payload).map_err(|err| {
            ControlRequestError::not_sent(
                &path,
                format!("failed to encode connector call request for {path}: {err}"),
            )
        })?;
        let timeout = budget.map(|b| b.timeout());
        let deadline = budget.map(|b| b.deadline());
        let (body, framed) = if self.remote.is_some() {
            (
                self.send_remote_connector_call(&request, timeout, deadline)
                    .await?,
                true,
            )
        } else {
            #[cfg(unix)]
            {
                if self.config.socket_path.exists() {
                    self.send_unix_connector_call(&request, timeout, deadline)
                        .await?
                } else {
                    self.send_tcp_connector_call(&request, timeout, deadline)
                        .await?
                }
            }
            #[cfg(not(unix))]
            {
                self.send_tcp_connector_call(&request, timeout, deadline)
                    .await?
            }
        };
        serde_json::from_slice(&body).map_err(|err| {
            if !framed && err.is_eof() {
                ControlRequestError::result_unknown(
                    &path,
                    format!(
                        "unexpected EOF decoding response body for POST {path} ({err}); result is unknown"
                    ),
                )
                .into()
            } else {
                anyhow::Error::new(err)
                    .context(format!("failed to decode response body for POST {path}"))
            }
        })
    }

    pub async fn delete_control_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
    ) -> Result<T> {
        let path = api_path(path);
        let body = self
            .send(RequestSpec::delete_json(&path, payload)?, true)
            .await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for DELETE {}", path))
    }

    /// Send a body-less control-plane `DELETE`.
    ///
    /// Routes that take no payload must use this instead of sending a JSON
    /// body the handler never reads: unread request bytes make a closing
    /// unix-socket connection fail with `ECONNRESET` on the client side even
    /// though the request was already applied.
    pub async fn delete_control<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let path = api_path(path);
        let body = self.send(RequestSpec::delete(&path), true).await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for DELETE {}", path))
    }

    pub async fn put_control_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
    ) -> Result<T> {
        let path = api_path(path);
        let body = self
            .send(RequestSpec::put_json(&path, payload)?, true)
            .await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for PUT {}", path))
    }

    pub async fn patch_control_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
    ) -> Result<T> {
        let path = api_path(path);
        let body = self
            .send(RequestSpec::patch_json(&path, payload)?, true)
            .await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("failed to decode response body for PATCH {}", path))
    }

    /// POST a local control request that synchronously runs connector discovery.
    /// Only the wait for the first response byte has no client-side deadline.
    pub async fn post_local_discovery_json(
        &self,
        path: &str,
        payload: &impl Serialize,
    ) -> Result<Value> {
        self.send_local_discovery_json(RequestSpec::post_json(&api_path(path), payload)?)
            .await
    }

    /// PUT a local control request with the same policy as shared connector sync.
    pub async fn put_local_discovery_json(
        &self,
        path: &str,
        payload: &impl Serialize,
    ) -> Result<Value> {
        self.send_local_discovery_json(RequestSpec::put_json(&api_path(path), payload)?)
            .await
    }

    async fn send_local_discovery_json(&self, request: RequestSpec) -> Result<Value> {
        anyhow::ensure!(
            request.path.starts_with("/api/")
                && request.path.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid connector discovery request path"
        );
        if self.remote.is_some() {
            let (builder, remote_origin) = self.prepare_http_request(&request, true).await?;
            let response = builder
                .send()
                .await
                .with_context(|| format!("failed to send {}", request.path))?;
            let status = response.status();
            let request_id = request_id_from_headers(response.headers());
            if let Some(origin) = remote_origin.as_ref() {
                transport_security::reject_redirect_if_present(origin, status, response.headers())?;
            }
            let bytes = read_http_response_body(response, &request.path, self.network).await?;
            let body =
                decode_or_error_with_request_id(status.as_u16(), bytes, &request.path, request_id)?;
            return serde_json::from_slice(&body).with_context(|| {
                format!("failed to decode discovery response for {}", request.path)
            });
        }
        #[cfg(unix)]
        let response = if self.config.socket_path.exists() {
            self.send_unix_with_response_start(&request, true, ResponseStart::WaitForDiscovery)
                .await?
        } else {
            self.send_tcp_discovery(&request).await?
        };
        #[cfg(not(unix))]
        let response = self.send_tcp_discovery(&request).await?;
        serde_json::from_slice(&response)
            .with_context(|| format!("failed to decode discovery response for {}", request.path))
    }

    async fn send(&self, request: RequestSpec, include_control_auth: bool) -> Result<Vec<u8>> {
        #[cfg(unix)]
        if self.remote.is_none() && self.config.socket_path.exists() {
            return self.send_unix(request, include_control_auth).await;
        }

        self.send_http(request, include_control_auth).await
    }

    async fn prepare_http_request(
        &self,
        request: &RequestSpec,
        include_control_auth: bool,
    ) -> Result<(
        reqwest::RequestBuilder,
        Option<holon_config::NormalizedOrigin>,
    )> {
        self.prepare_http_request_with_policy(request, include_control_auth, self.network, None)
            .await
    }

    async fn prepare_http_request_with_policy(
        &self,
        request: &RequestSpec,
        include_control_auth: bool,
        mut policy: TuiNetworkPolicy,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(
        reqwest::RequestBuilder,
        Option<holon_config::NormalizedOrigin>,
    )> {
        let (client, remote_origin, bearer) = if let Some(remote) = &self.remote {
            // 1. Re-verify active session for profile-session clients BEFORE touching the network.
            let bearer = remote
                .bearer_secret_after_session_check()?
                .map(ToOwned::to_owned);
            // 2. Re-validate DNS and transport policy on every request and reconnect.
            let target = match deadline {
                Some(deadline) => {
                    let Some(remaining) = remaining_before_deadline(deadline) else {
                        return Err(anyhow!(
                            "timed out before resolving remote target for {}",
                            request.path
                        ));
                    };
                    tokio::time::timeout(
                        remaining,
                        transport_security::evaluate_origin_transport(
                            &remote.origin,
                            remote.resolver.as_ref(),
                        ),
                    )
                    .await
                    .map_err(|_| {
                        anyhow!("timed out resolving remote target for {}", request.path)
                    })??
                }
                None => {
                    transport_security::evaluate_origin_transport(
                        &remote.origin,
                        remote.resolver.as_ref(),
                    )
                    .await?
                }
            };
            transport_security::enforce_lan_http_confirmation(&target, remote.lan_http_confirmed)?;
            if let Some(deadline) = deadline {
                let Some(remaining) = remaining_before_deadline(deadline) else {
                    return Err(anyhow!(
                        "timed out before connecting to remote target for {}",
                        request.path
                    ));
                };
                policy.connect_timeout = policy.connect_timeout.min(remaining);
            }
            let pinned = transport_security::build_pinned_http_client(&target, policy)?;
            (pinned, Some(remote.origin.clone()), bearer)
        } else {
            let bearer = if include_control_auth {
                self.config.control_token.clone()
            } else {
                None
            };
            (self.http.clone(), None, bearer)
        };

        let url = self.http_url_for(&request.path);
        let mut builder = match request.method {
            HttpMethod::Get => client.get(url),
            HttpMethod::Post => client.post(url),
            HttpMethod::Put => client.put(url),
            HttpMethod::Delete => client.delete(url),
            HttpMethod::Patch => client.patch(url),
        };
        if let Some(token) = bearer {
            builder = builder.bearer_auth(token);
        }
        if let Some(caller) = &self.caller_agent_id {
            builder = builder.header(HOLON_CALLER_AGENT_ID_HEADER, caller);
        }
        if let Some(body) = request.body.clone() {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        Ok((builder, remote_origin))
    }

    async fn send_http(&self, request: RequestSpec, include_control_auth: bool) -> Result<Vec<u8>> {
        let (builder, remote_origin) = self
            .prepare_http_request(&request, include_control_auth)
            .await?;
        let response = tokio::time::timeout(self.network.read_idle_timeout, builder.send())
            .await
            .map_err(|_| {
                anyhow!(
                    "timed out waiting for response headers for {}",
                    request.path
                )
            })?
            .with_context(|| format!("failed to send {}", request.path))?;
        let status = response.status();
        let request_id = request_id_from_headers(response.headers());
        if let Some(origin) = remote_origin.as_ref() {
            transport_security::reject_redirect_if_present(origin, status, response.headers())?;
        }
        let bytes = read_http_response_body(response, &request.path, self.network).await?;
        decode_or_error_with_request_id(status.as_u16(), bytes, &request.path, request_id)
    }

    async fn stream_http_events(
        &self,
        path: &str,
        include_control_auth: bool,
        runtime_contract: bool,
    ) -> Result<LocalEventStream> {
        let request = RequestSpec::get(path);
        let (builder, remote_origin) = self
            .prepare_http_request(&request, include_control_auth)
            .await?;
        let builder = builder.header(reqwest::header::ACCEPT, "text/event-stream");
        let response = tokio::time::timeout(self.network.read_idle_timeout, builder.send())
            .await
            .map_err(|_| anyhow!("timed out opening event stream {}", path))?
            .with_context(|| format!("failed to open event stream {}", path))?;
        let status = response.status();
        let request_id = request_id_from_headers(response.headers());
        if let Some(origin) = remote_origin.as_ref() {
            transport_security::reject_redirect_if_present(origin, status, response.headers())?;
        }
        if !status.is_success() {
            let bytes = read_http_response_body(response, path, self.network).await?;
            decode_or_error_with_request_id(status.as_u16(), bytes, path, request_id)?;
            unreachable!("decode_or_error returns Ok only for successful responses");
        }
        Ok(LocalEventStream {
            contract_version: if runtime_contract {
                event_contract_version_from_headers(response.headers())?
            } else {
                0
            },
            transport: EventStreamTransport::Http(response),
            frame_buffer: Vec::new(),
            idle_timeout: self.network.stream_idle_timeout,
        })
    }

    fn http_url_for(&self, path: &str) -> String {
        if let Some(remote) = &self.remote {
            format!("{}{}", remote.base_url, path)
        } else {
            format!("http://{}{}", self.config.http_addr, path)
        }
    }

    async fn send_remote_connector_call(
        &self,
        request: &RequestSpec,
        timeout: Option<Duration>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Vec<u8>> {
        if let (Some(limit), Some(deadline)) = (timeout, deadline) {
            if remaining_before_deadline(deadline).is_none() {
                return Err(ControlRequestError::not_sent(
                    &request.path,
                    format!(
                        "connector call timed out after {} before sending remote request {}",
                        format_duration(limit),
                        request.path
                    ),
                )
                .into());
            }
        }
        let (builder, remote_origin) = self
            .prepare_http_request_with_policy(request, true, self.network, deadline)
            .await
            .map_err(|err| ControlRequestError::not_sent(&request.path, err.to_string()))?;
        let response = match (timeout, deadline) {
            (Some(limit), Some(deadline)) => {
                let Some(remaining) = remaining_before_deadline(deadline) else {
                    return Err(ControlRequestError::not_sent(
                        &request.path,
                        format!(
                            "connector call timed out after {} before sending remote request {}",
                            format_duration(limit),
                            request.path
                        ),
                    )
                    .into());
                };
                match tokio::time::timeout(remaining, builder.send()).await {
                    Ok(Ok(response)) => response,
                    Ok(Err(err)) => {
                        return Err(classify_remote_connector_send_error(&request.path, err).into());
                    }
                    Err(_) => {
                        return Err(ControlRequestError::result_unknown(
                            &request.path,
                            format!(
                                "connector call timed out after {} waiting for remote response {}; result is unknown",
                                format_duration(limit),
                                request.path
                            ),
                        )
                        .into());
                    }
                }
            }
            _ => match builder.send().await {
                Ok(response) => response,
                Err(err) => {
                    return Err(classify_remote_connector_send_error(&request.path, err).into());
                }
            },
        };
        let status = response.status();
        let request_id = request_id_from_headers(response.headers());
        if let Some(origin) = remote_origin.as_ref() {
            transport_security::reject_redirect_if_present(origin, status, response.headers())?;
        }
        let bytes = read_http_response_body_for_connector_call(
            response,
            &request.path,
            self.network,
            timeout,
            deadline,
        )
        .await?;
        decode_or_error_with_request_id(status.as_u16(), bytes, &request.path, request_id)
    }

    async fn send_tcp_connector_call(
        &self,
        request: &RequestSpec,
        timeout: Option<Duration>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(Vec<u8>, bool)> {
        let url = url::Url::parse(&format!("http://{}", self.config.http_addr))
            .ok()
            .filter(|url| {
                url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or_else(|| {
                ControlRequestError::not_sent(
                    &request.path,
                    "invalid daemon TCP endpoint: expected a host and optional port",
                )
            })?;
        let host = url.host_str().ok_or_else(|| {
            ControlRequestError::not_sent(&request.path, "missing daemon TCP host")
        })?;
        let port = url.port().unwrap_or(80);
        let Some(connect_budget) = pre_send_budget(self.network.connect_timeout, deadline) else {
            return Err(ControlRequestError::not_sent(
                &request.path,
                format!("timed out before connecting to Holon control TCP endpoint {host}:{port}"),
            )
            .into());
        };
        let stream = tokio::time::timeout(
            connect_budget,
            tokio::net::TcpStream::connect((
                host.trim_start_matches('[').trim_end_matches(']'),
                port,
            )),
        )
        .await
        .map_err(|_| {
            ControlRequestError::not_sent(
                &request.path,
                format!("timed out connecting to Holon control TCP endpoint {host}:{port}"),
            )
        })?
        .map_err(|err| {
            ControlRequestError::not_sent(
                &request.path,
                format!("failed to connect to Holon control TCP endpoint {host}:{port}: {err}"),
            )
        })?;
        self.send_daemon_http1_connector_call(
            stream,
            request,
            true,
            &url[url::Position::BeforeHost..url::Position::AfterPort],
            "TCP",
            timeout,
            deadline,
        )
        .await
    }

    #[cfg(unix)]
    async fn send_unix_connector_call(
        &self,
        request: &RequestSpec,
        timeout: Option<Duration>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(Vec<u8>, bool)> {
        let Some(connect_budget) = pre_send_budget(self.network.connect_timeout, deadline) else {
            return Err(ControlRequestError::not_sent(
                &request.path,
                format!(
                    "timed out before connecting to Holon control socket {}",
                    self.config.socket_path.display()
                ),
            )
            .into());
        };
        let stream = tokio::time::timeout(
            connect_budget,
            tokio::net::UnixStream::connect(&self.config.socket_path),
        )
        .await
        .map_err(|_| {
            ControlRequestError::not_sent(
                &request.path,
                format!(
                    "timed out connecting to Holon control socket {}",
                    self.config.socket_path.display()
                ),
            )
        })?
        .map_err(|err| {
            ControlRequestError::not_sent(
                &request.path,
                format!(
                    "failed to connect to Holon control socket {}: {err}",
                    self.config.socket_path.display()
                ),
            )
        })?;
        self.send_daemon_http1_connector_call(
            stream,
            request,
            true,
            "localhost",
            "unix-socket",
            timeout,
            deadline,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_daemon_http1_connector_call(
        &self,
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        request: &RequestSpec,
        include_control_auth: bool,
        host: &str,
        transport: &str,
        timeout: Option<Duration>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(Vec<u8>, bool)> {
        use tokio::io::AsyncWriteExt;

        let method = match request.method {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Delete => "DELETE",
            HttpMethod::Patch => "PATCH",
        };
        let mut raw = format!(
            "{method} {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: application/json\r\n",
            request.path
        );
        if include_control_auth {
            if let Some(token) = &self.config.control_token {
                let auth = authorization_header_value(token)
                    .map_err(|err| ControlRequestError::not_sent(&request.path, err.to_string()))?;
                raw.push_str(&format!("Authorization: {auth}\r\n"));
            }
        }
        if let Some(caller) = &self.caller_agent_id {
            raw.push_str(&format!("{HOLON_CALLER_AGENT_ID_HEADER}: {caller}\r\n"));
        }
        let body_len = request.body.as_ref().map(|body| body.len()).unwrap_or(0);
        raw.push_str(&format!("Content-Length: {body_len}\r\n"));
        if request.body.is_some() {
            raw.push_str("Content-Type: application/json\r\n");
        }
        raw.push_str("\r\n");

        // Reject an already-expired deadline before polling the first write:
        // tokio::time::timeout(Duration::ZERO, ...) can still poll the inner
        // future once and flush a small side-effecting request onto a ready socket.
        let Some(write_budget) = pre_send_budget(self.network.read_idle_timeout, deadline) else {
            return Err(ControlRequestError::not_sent(
                &request.path,
                format!(
                    "timed out before writing {transport} request for {}",
                    request.path
                ),
            )
            .into());
        };
        tokio::time::timeout(write_budget, async {
            stream.write_all(raw.as_bytes()).await?;
            if let Some(body) = request.body.as_ref() {
                stream.write_all(body).await?;
            }
            stream.flush().await
        })
        .await
        .map_err(|_| {
            ControlRequestError::not_sent(
                &request.path,
                format!("timed out writing {transport} request for {}", request.path),
            )
        })?
        .map_err(|err| {
            ControlRequestError::not_sent(
                &request.path,
                format!(
                    "failed to write {transport} request for {}: {err}",
                    request.path
                ),
            )
        })?;

        let response = read_connector_call_response(
            &mut stream,
            &request.path,
            transport,
            self.network,
            timeout,
            deadline,
        )
        .await?;
        if response.is_empty() {
            return Err(ControlRequestError::result_unknown(
                &request.path,
                format!(
                    "unexpected EOF waiting for {transport} response {}; result is unknown",
                    request.path
                ),
            )
            .into());
        }
        let parsed = parse_http_response_strict(&response).map_err(|err| {
            ControlRequestError::result_unknown(
                &request.path,
                format!(
                    "incomplete or unreadable {transport} response for {} ({err}); result is unknown",
                    request.path
                ),
            )
        })?;
        let body = decode_or_error_with_request_id(
            parsed.status_code,
            parsed.body,
            &request.path,
            parsed.request_id,
        )?;
        Ok((body, parsed.framed))
    }

    async fn send_tcp_discovery(&self, request: &RequestSpec) -> Result<Vec<u8>> {
        // reqwest's send() combines request writes and waiting for headers.
        // Use the daemon's direct HTTP/1.1 transport to time those phases
        // separately, without changing ordinary TCP or remote requests.
        let url = url::Url::parse(&format!("http://{}", self.config.http_addr))
            .ok()
            .filter(|url| {
                url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .context("invalid daemon TCP endpoint: expected a host and optional port")?;
        let host = url.host_str().context("missing daemon TCP host")?;
        let port = url.port().unwrap_or(80);
        let stream = tokio::time::timeout(
            self.network.connect_timeout,
            tokio::net::TcpStream::connect((
                host.trim_start_matches('[').trim_end_matches(']'),
                port,
            )),
        )
        .await
        .with_context(|| {
            format!("timed out connecting to Holon control TCP endpoint {host}:{port}")
        })?
        .with_context(|| {
            format!("failed to connect to Holon control TCP endpoint {host}:{port}")
        })?;
        self.send_daemon_http1(
            stream,
            request,
            true,
            &url[url::Position::BeforeHost..url::Position::AfterPort],
            "TCP",
            ResponseStart::WaitForDiscovery,
        )
        .await
    }

    #[cfg(unix)]
    async fn send_unix(&self, request: RequestSpec, include_control_auth: bool) -> Result<Vec<u8>> {
        self.send_unix_with_response_start(
            &request,
            include_control_auth,
            ResponseStart::ReadIdleTimeout,
        )
        .await
    }

    #[cfg(unix)]
    async fn send_unix_with_response_start(
        &self,
        request: &RequestSpec,
        include_control_auth: bool,
        response_start: ResponseStart,
    ) -> Result<Vec<u8>> {
        let stream = tokio::time::timeout(
            self.network.connect_timeout,
            tokio::net::UnixStream::connect(&self.config.socket_path),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "timed out connecting to Holon control socket {}",
                self.config.socket_path.display()
            )
        })?
        .with_context(|| {
            format!(
                "failed to connect to Holon control socket {}",
                self.config.socket_path.display()
            )
        })?;
        self.send_daemon_http1(
            stream,
            request,
            include_control_auth,
            "localhost",
            "unix-socket",
            response_start,
        )
        .await
    }

    async fn send_daemon_http1(
        &self,
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        request: &RequestSpec,
        include_control_auth: bool,
        host: &str,
        transport: &str,
        response_start: ResponseStart,
    ) -> Result<Vec<u8>> {
        use tokio::io::AsyncWriteExt;

        let method = match request.method {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Delete => "DELETE",
            HttpMethod::Patch => "PATCH",
        };
        let mut raw = format!(
            "{method} {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: application/json\r\n",
            request.path
        );
        if include_control_auth {
            if let Some(token) = &self.config.control_token {
                raw.push_str(&format!(
                    "Authorization: {}\r\n",
                    authorization_header_value(token)?
                ));
            }
        }
        if let Some(caller) = &self.caller_agent_id {
            raw.push_str(&format!("{HOLON_CALLER_AGENT_ID_HEADER}: {caller}\r\n"));
        }
        let body_len = request.body.as_ref().map(|body| body.len()).unwrap_or(0);
        raw.push_str(&format!("Content-Length: {body_len}\r\n"));
        if request.body.is_some() {
            raw.push_str("Content-Type: application/json\r\n");
        }
        raw.push_str("\r\n");

        tokio::time::timeout(self.network.read_idle_timeout, async {
            stream.write_all(raw.as_bytes()).await?;
            if let Some(body) = request.body.as_ref() {
                stream.write_all(body).await?;
            }
            stream.flush().await
        })
        .await
        .map_err(|_| anyhow!("timed out writing {transport} request for {}", request.path))??;

        let response = read_daemon_response(
            &mut stream,
            &request.path,
            transport,
            self.network,
            response_start,
        )
        .await?;
        let parsed = parse_http_response(&response).with_context(|| {
            format!("failed to parse {transport} response for {}", request.path)
        })?;
        decode_or_error_with_request_id(
            parsed.status_code,
            parsed.body,
            &request.path,
            parsed.request_id,
        )
    }

    #[cfg(unix)]
    async fn stream_unix_events(
        &self,
        path: &str,
        include_control_auth: bool,
        runtime_contract: bool,
    ) -> Result<UnixEventStream> {
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        validate_unix_request_target(path)?;

        let mut stream = tokio::time::timeout(
            self.network.connect_timeout,
            UnixStream::connect(&self.config.socket_path),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "timed out connecting to Holon control socket {}",
                self.config.socket_path.display()
            )
        })?
        .with_context(|| {
            format!(
                "failed to connect to Holon control socket {}",
                self.config.socket_path.display()
            )
        })?;

        let mut raw = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\nAccept: text/event-stream\r\n",
        );
        if include_control_auth {
            if let Some(token) = &self.config.control_token {
                raw.push_str(&format!(
                    "Authorization: {}\r\n",
                    authorization_header_value(token)?
                ));
            }
        }
        raw.push_str("Content-Length: 0\r\n\r\n");

        stream.write_all(raw.as_bytes()).await?;
        stream.flush().await?;

        let response = read_unix_response_head(&mut stream, runtime_contract)
            .await
            .with_context(|| format!("failed to parse unix-socket response for {path}"))?;
        if !(200..300).contains(&response.status_code) {
            let status_code = response.status_code;
            let request_id = response.request_id;
            let content_length = response.content_length;
            let stream = UnixEventStream {
                stream,
                body_buffer: response.body,
                chunked: response.chunked,
                contract_version: response.contract_version,
                current_chunk_size: None,
                eof: false,
            };
            let body = stream.read_error_body(content_length).await?;
            decode_or_error_with_request_id(status_code, body, path, request_id)?;
            unreachable!("decode_or_error returns Ok only for successful responses");
        }

        Ok(UnixEventStream {
            stream,
            body_buffer: response.body,
            chunked: response.chunked,
            contract_version: response.contract_version,
            current_chunk_size: None,
            eof: false,
        })
    }
}

fn encode_runtime_credential_path(profile: &str) -> Result<String> {
    let profile = holon_config::normalize_credential_profile_id(profile)?;
    if matches!(profile.as_str(), "." | "..") {
        return Err(anyhow!(
            "dot-segment credential ids cannot be addressed over HTTP"
        ));
    }
    let mut path = String::from("/control/runtime/credentials/");
    for byte in profile.bytes() {
        use std::fmt::Write as _;
        write!(path, "%{byte:02X}").expect("writing to a String cannot fail");
    }
    Ok(path)
}

fn annotate_ambiguous_credential_mutation(error: anyhow::Error) -> anyhow::Error {
    if error
        .downcast_ref::<LocalHttpError>()
        .is_some_and(|http| (400..500).contains(&http.status_code))
        || error
            .downcast_ref::<profile_auth::SessionRevokedError>()
            .is_some()
    {
        error
    } else {
        error
            .context("credential commit outcome unknown; inspect the remote daemon before retrying")
    }
}

pub fn normalize_remote_base_url(value: String) -> Result<String> {
    holon_config::normalize_profile_origin(&value)
        .map(|origin| origin.canonical)
        .with_context(|| "invalid remote connect URL".to_string())
}

pub fn normalize_control_base_url(value: String, label: &str) -> Result<String> {
    normalize_http_base_url(value, label)
}

fn normalize_http_base_url(value: String, label: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("{label} must not be empty"));
    }
    let url =
        reqwest::Url::parse(trimmed).with_context(|| format!("invalid {label} {trimmed:?}"))?;
    match url.scheme() {
        "http" | "https" => {}
        scheme => return Err(anyhow!("{label} must use http or https, got {scheme}")),
    }
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("{label} must include a host"))?;
    if url.query().is_some() {
        return Err(anyhow!("{label} must not include a query string"));
    }
    if host == "0.0.0.0" || host == "::" || host.eq_ignore_ascii_case("[::]") {
        return Err(anyhow!(
            "{label} must use a client-reachable host, not {host}"
        ));
    }
    let mut normalized = url;
    normalized.set_fragment(None);
    if normalized.path() == "/" {
        normalized.set_path("");
    }
    Ok(normalized.as_str().trim_end_matches('/').to_string())
}

#[derive(Clone)]
struct RequestSpec {
    method: HttpMethod,
    path: String,
    body: Option<Vec<u8>>,
}

impl RequestSpec {
    fn get(path: &str) -> Self {
        Self {
            method: HttpMethod::Get,
            path: path.to_string(),
            body: None,
        }
    }

    fn post_json<B: Serialize>(path: &str, payload: &B) -> Result<Self> {
        Ok(Self {
            method: HttpMethod::Post,
            path: path.to_string(),
            body: Some(serde_json::to_vec(payload)?),
        })
    }

    fn delete_json<B: Serialize>(path: &str, payload: &B) -> Result<Self> {
        Ok(Self {
            method: HttpMethod::Delete,
            path: path.to_string(),
            body: Some(serde_json::to_vec(payload)?),
        })
    }

    fn delete(path: &str) -> Self {
        Self {
            method: HttpMethod::Delete,
            path: path.to_string(),
            body: None,
        }
    }

    fn patch_json<B: Serialize>(path: &str, payload: &B) -> Result<Self> {
        Ok(Self {
            method: HttpMethod::Patch,
            path: path.to_string(),
            body: Some(serde_json::to_vec(payload)?),
        })
    }

    fn put_json<B: Serialize>(path: &str, payload: &B) -> Result<Self> {
        Ok(Self {
            method: HttpMethod::Put,
            path: path.to_string(),
            body: Some(serde_json::to_vec(payload)?),
        })
    }
}

#[derive(Clone, Copy)]
enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
    Patch,
}

impl LocalEventStream {
    /// Read projected SSE JSON without assuming a runtime-event envelope.
    pub async fn next_json(&mut self) -> Result<Value> {
        loop {
            while let Some(frame) = take_next_sse_frame(&mut self.frame_buffer)? {
                let data = std::str::from_utf8(&frame)?
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if !data.is_empty() {
                    return serde_json::from_str(&data).context("invalid projected SSE JSON");
                }
            }
            let chunk = tokio::time::timeout(self.idle_timeout, self.read_body_chunk())
                .await
                .context("projected stream idle timeout")??
                .ok_or_else(|| anyhow!("projected stream ended"))?;
            self.frame_buffer.extend_from_slice(&chunk);
        }
    }

    pub async fn next_event(&mut self) -> Result<AgentStreamEvent> {
        loop {
            while let Some(frame) = take_next_sse_frame(&mut self.frame_buffer)? {
                if let Some(event) = parse_sse_frame(&frame, self.contract_version)? {
                    return Ok(event);
                }
            }

            let timeout = self.idle_timeout;
            let chunk = tokio::time::timeout(timeout, self.read_body_chunk())
                .await
                .map_err(|_| {
                    anyhow!(
                        "event stream idle timeout after {}",
                        format_duration(timeout)
                    )
                })??;
            let chunk = chunk.ok_or_else(|| anyhow!("sse stream ended"))?;
            self.frame_buffer.extend_from_slice(&chunk);
        }
    }

    async fn read_body_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        match &mut self.transport {
            EventStreamTransport::Http(response) => response
                .chunk()
                .await
                .context("failed to read HTTP event stream chunk")
                .map(|chunk| chunk.map(|bytes| bytes.to_vec())),
            #[cfg(unix)]
            EventStreamTransport::Unix(stream) => stream.read_body_chunk().await,
        }
    }
}

fn format_duration(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        format!("{}s", duration.as_secs())
    } else {
        format!("{duration:?}")
    }
}

#[cfg(unix)]
impl UnixEventStream {
    async fn read_body_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        use tokio::io::AsyncReadExt;

        if self.eof {
            return Ok(None);
        }

        if !self.chunked {
            if !self.body_buffer.is_empty() {
                return Ok(Some(std::mem::take(&mut self.body_buffer)));
            }
            let mut buffer = [0u8; 8192];
            let read = self.stream.read(&mut buffer).await?;
            if read == 0 {
                self.eof = true;
                return Ok(None);
            }
            return Ok(Some(buffer[..read].to_vec()));
        }

        loop {
            if let Some(size) = self.current_chunk_size {
                let required = size
                    .checked_add(2)
                    .ok_or_else(|| anyhow!("malformed chunked response: chunk size overflow"))?;
                if self.body_buffer.len() < required {
                    if !self.read_more().await? {
                        return Err(anyhow!("malformed chunked response: truncated chunk"));
                    }
                    continue;
                }
                let data = self.body_buffer.drain(..size).collect::<Vec<_>>();
                let terminator = self.body_buffer.drain(..2).collect::<Vec<_>>();
                if terminator.as_slice() != b"\r\n" {
                    return Err(anyhow!(
                        "malformed chunked response: missing chunk terminator"
                    ));
                }
                self.current_chunk_size = None;
                return Ok(Some(data));
            }

            if let Some(size_line_end) = find_bytes(&self.body_buffer, b"\r\n") {
                let size_line = std::str::from_utf8(&self.body_buffer[..size_line_end])
                    .context("malformed chunked response: non-utf8 size line")?;
                let size_hex = size_line.split(';').next().unwrap_or_default().trim();
                let size = usize::from_str_radix(size_hex, 16).with_context(|| {
                    format!("malformed chunked response: invalid size {size_hex}")
                })?;
                self.body_buffer.drain(..size_line_end + 2);
                if size == 0 {
                    while self.body_buffer.len() < 2 {
                        if !self.read_more().await? {
                            break;
                        }
                    }
                    if self.body_buffer.starts_with(b"\r\n") {
                        self.body_buffer.drain(..2);
                    }
                    self.eof = true;
                    return Ok(None);
                }
                self.current_chunk_size = Some(size);
                continue;
            }

            if !self.read_more().await? {
                return Err(anyhow!(
                    "malformed chunked response: missing size line terminator"
                ));
            }
        }
    }

    async fn read_more(&mut self) -> Result<bool> {
        use tokio::io::AsyncReadExt;

        let mut buffer = [0u8; 8192];
        let read = self.stream.read(&mut buffer).await?;
        if read == 0 {
            return Ok(false);
        }
        self.body_buffer.extend_from_slice(&buffer[..read]);
        Ok(true)
    }

    /// Read the whole body of a non-2xx response without waiting for connection
    /// close. Chunked and `Content-Length` bodies end at their framing boundary
    /// so a keep-alive connection that stays open cannot stall the error until
    /// the open timeout; only unframed bodies are delimited by EOF.
    async fn read_error_body(mut self, content_length: Option<usize>) -> Result<Vec<u8>> {
        use tokio::io::AsyncReadExt;

        if self.chunked {
            let mut body = Vec::new();
            while let Some(chunk) = self.read_body_chunk().await? {
                body.extend_from_slice(&chunk);
            }
            return Ok(body);
        }

        let Some(len) = content_length else {
            let mut tail = Vec::new();
            self.stream.read_to_end(&mut tail).await?;
            self.body_buffer.extend_from_slice(&tail);
            return Ok(self.body_buffer);
        };

        while self.body_buffer.len() < len {
            let mut chunk = [0u8; 8192];
            let remaining = len - self.body_buffer.len();
            let read_len = remaining.min(chunk.len());
            let read = self.stream.read(&mut chunk[..read_len]).await?;
            if read == 0 {
                return Err(anyhow!("malformed HTTP response: truncated body"));
            }
            self.body_buffer.extend_from_slice(&chunk[..read]);
        }
        self.body_buffer.truncate(len);
        Ok(self.body_buffer)
    }
}

struct ParsedHttpResponse {
    status_code: u16,
    request_id: Option<String>,
    body: Vec<u8>,
}

struct ParsedHttpResponseHead {
    status_code: u16,
    request_id: Option<String>,
    chunked: bool,
    /// Exact body length advertised by `Content-Length`; unused when `chunked`.
    content_length: Option<usize>,
    contract_version: u32,
    body: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct ErrorPayload {
    /// Declared only so the fixed `ok` field stays out of `extensions`.
    #[allow(dead_code)]
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    hint: Option<String>,
    #[serde(default)]
    domain: Option<RuntimeErrorDomain>,
    #[serde(default)]
    retryable: Option<bool>,
    #[serde(default)]
    context: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    correlation: Box<RuntimeErrorContext>,
    #[serde(flatten)]
    extensions: std::collections::BTreeMap<String, serde_json::Value>,
}

#[cfg(test)]
fn deletion_resources_path(original: Option<(&str, u64)>) -> Result<String> {
    deletion_resources_path_filtered(original, false, None)
}

fn deletion_resources_path_filtered(
    original: Option<(&str, u64)>,
    include_incomplete: bool,
    execution_root_id: Option<&str>,
) -> Result<String> {
    let mut path = "/control/agent-deletions/resources".to_owned();
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    let mut has_query = false;
    if let Some((id, incarnation)) = original {
        anyhow::ensure!(!id.is_empty(), "invalid deletion id");
        serializer.append_pair("deletion_id", id);
        serializer.append_pair("incarnation", &incarnation.to_string());
        has_query = true;
    }
    if include_incomplete {
        serializer.append_pair("include_incomplete", "true");
        has_query = true;
    }
    if let Some(root) = execution_root_id {
        anyhow::ensure!(!root.is_empty(), "invalid execution root id");
        serializer.append_pair("execution_root_id", root);
        has_query = true;
    }
    if has_query {
        path.push('?');
        path.push_str(&serializer.finish());
    }
    Ok(path)
}

fn event_stream_path(agent_id: &str, request: &EventStreamRequest) -> Result<String> {
    let mut url = reqwest::Url::parse("http://localhost")
        .context("failed to initialize event stream URL builder")?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("failed to build event stream path"))?
        .extend(["agents", agent_id, "events", "stream"]);
    {
        let mut query = url.query_pairs_mut();
        if let Some(limit) = request.limit {
            query.append_pair("limit", &limit.to_string());
        }
        if let Some(after_seq) = request.after_seq {
            query.append_pair("after_seq", &after_seq.to_string());
        }
    }

    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Ok(api_path(&path))
}

fn event_page_path(agent_id: &str, request: &EventPageRequest) -> Result<String> {
    let mut url =
        reqwest::Url::parse("http://localhost").context("failed to initialize event page URL")?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("failed to build event page path"))?
        .extend(["agents", agent_id, "events"]);
    {
        let mut query = url.query_pairs_mut();
        if let Some(limit) = request.limit {
            query.append_pair("limit", &limit.to_string());
        }
        if let Some(before_seq) = request.before_seq {
            query.append_pair("before_seq", &before_seq.to_string());
        }
        if let Some(after_seq) = request.after_seq {
            query.append_pair("after_seq", &after_seq.to_string());
        }
        if let Some(order) = request.order.as_deref() {
            query.append_pair("order", order);
        }
    }
    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Ok(api_path(&path))
}

fn validate_unix_request_target(path: &str) -> Result<()> {
    if !path.starts_with('/') {
        return Err(anyhow!(
            "invalid unix event stream request target: expected origin-form path"
        ));
    }
    if !path.is_ascii() {
        return Err(anyhow!(
            "invalid unix event stream request target: non-ASCII bytes are not allowed"
        ));
    }
    if path
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte == b' ')
    {
        return Err(anyhow!(
            "invalid unix event stream request target: control or space characters are not allowed"
        ));
    }
    Ok(())
}

fn validate_header_value(header_name: &str, value: &str) -> Result<()> {
    reqwest::header::HeaderValue::from_str(value)
        .with_context(|| format!("invalid {header_name} header value"))?;
    Ok(())
}

fn authorization_header_value(token: &str) -> Result<String> {
    let value = format!("Bearer {token}");
    validate_header_value("Authorization", &value)?;
    Ok(value)
}

fn find_bytes(buffer: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    buffer
        .windows(needle.len())
        .position(|window| window == needle)
}

fn take_next_sse_frame(buffer: &mut Vec<u8>) -> Result<Option<Vec<u8>>> {
    let split = [b"\r\n\r\n".as_slice(), b"\n\n".as_slice()]
        .into_iter()
        .filter_map(|delimiter| find_bytes(buffer, delimiter).map(|index| (index, delimiter.len())))
        .min_by_key(|(index, _)| *index);
    let Some((index, delimiter_len)) = split else {
        return Ok(None);
    };
    let frame = buffer[..index].to_vec();
    buffer.drain(..index + delimiter_len);
    Ok(Some(frame))
}

fn parse_sse_frame(frame: &[u8], contract_version: u32) -> Result<Option<AgentStreamEvent>> {
    let text = std::str::from_utf8(frame).context("malformed sse frame: non-utf8 payload")?;
    let mut id = String::new();
    let mut event = String::new();
    let mut data_lines = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.starts_with(':') {
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("id:") {
            id = value.trim().to_string();
        } else if let Some(value) = trimmed.strip_prefix("event:") {
            event = value.trim().to_string();
        } else if let Some(value) = trimmed.strip_prefix("data:") {
            data_lines.push(value.trim_start().to_string());
        }
    }

    if data_lines.is_empty() {
        return Ok(None);
    }

    let data: StreamEventEnvelope = serde_json::from_str(&data_lines.join("\n"))
        .context("failed to decode SSE event payload as JSON")?;
    Ok(Some(AgentStreamEvent {
        id,
        event,
        data,
        contract_version,
    }))
}

#[cfg(unix)]
async fn read_unix_response_head(
    stream: &mut tokio::net::UnixStream,
    runtime_contract: bool,
) -> Result<ParsedHttpResponseHead> {
    use tokio::io::AsyncReadExt;

    let mut buffer = Vec::new();
    let (header_end, delimiter_len) = loop {
        if let Some(index) = find_bytes(&buffer, b"\r\n\r\n") {
            break (index, 4);
        }
        if let Some(index) = find_bytes(&buffer, b"\n\n") {
            break (index, 2);
        }

        let mut chunk = [0u8; 8192];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(anyhow!(
                "malformed HTTP response: missing header terminator"
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let header_bytes = &buffer[..header_end];
    let body = buffer[header_end + delimiter_len..].to_vec();
    let header_text = std::str::from_utf8(header_bytes)
        .context("malformed HTTP response: headers are not valid UTF-8")?;
    let mut lines = header_text.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| anyhow!("malformed HTTP response: missing status line"))?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("malformed HTTP response: missing status code"))?
        .parse::<u16>()
        .context("malformed HTTP response: invalid status code")?;
    let mut chunked = false;
    let mut content_length = None;
    let mut contract_version = None;
    let mut request_id = None;
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        } else if let Some(value) = lower.strip_prefix("content-length:") {
            // Chunked framing overrides `Content-Length`; a malformed value
            // leaves the body EOF-delimited.
            content_length = value.trim().parse::<usize>().ok();
        } else if let Some(value) =
            lower.strip_prefix(holon_domain::runtime_event::EVENT_CONTRACT_VERSION_HEADER)
        {
            contract_version = value.trim_start_matches(':').trim().parse::<u32>().ok();
        } else if line
            .get(..13)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-request-id:"))
        {
            request_id = sanitize_client_request_id(&line[13..]);
        }
    }

    Ok(ParsedHttpResponseHead {
        status_code,
        request_id,
        chunked,
        content_length,
        contract_version: if runtime_contract && (200..300).contains(&status_code) {
            validate_event_contract_version(contract_version.ok_or_else(|| {
                anyhow!(
                    "event stream response is missing {}",
                    holon_domain::runtime_event::EVENT_CONTRACT_VERSION_HEADER
                )
            })?)?
        } else {
            0
        },
        body,
    })
}

fn event_contract_version_from_headers(headers: &reqwest::header::HeaderMap) -> Result<u32> {
    let version = headers
        .get(holon_domain::runtime_event::EVENT_CONTRACT_VERSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u32>().ok())
        .ok_or_else(|| {
            anyhow!(
                "event stream response has missing or malformed {}",
                holon_domain::runtime_event::EVENT_CONTRACT_VERSION_HEADER
            )
        })?;
    validate_event_contract_version(version)
}

fn validate_event_contract_version(version: u32) -> Result<u32> {
    if version != holon_domain::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION {
        return Err(anyhow!(
            "unsupported event contract version {version}; expected {}",
            holon_domain::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION
        ));
    }
    Ok(version)
}

fn decode_or_error(status_code: u16, body: Vec<u8>, path: &str) -> Result<Vec<u8>> {
    decode_or_error_with_request_id(status_code, body, path, None)
}

fn decode_or_error_with_request_id(
    status_code: u16,
    body: Vec<u8>,
    path: &str,
    request_id: Option<String>,
) -> Result<Vec<u8>> {
    if (200..300).contains(&status_code) {
        return Ok(body);
    }

    let payload = serde_json::from_slice::<ErrorPayload>(&body).ok();
    let message = payload
        .as_ref()
        .and_then(|value| value.error.as_deref())
        .map(ToString::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(&body).trim().to_string());
    let code = payload.as_ref().and_then(|value| value.code.clone());
    let hint = payload.as_ref().and_then(|value| value.hint.clone());
    let domain = payload.as_ref().and_then(|value| value.domain);
    let retryable = payload.as_ref().and_then(|value| value.retryable);
    let context = payload
        .as_ref()
        .map(|value| value.context.clone())
        .unwrap_or_default();
    let correlation = payload
        .as_ref()
        .map(|value| value.correlation.clone())
        .unwrap_or_default();
    let extensions = payload
        .as_ref()
        .map(|value| value.extensions.clone())
        .unwrap_or_default();
    Err(LocalHttpError {
        path: path.to_string(),
        status_code,
        request_id,
        message,
        code,
        hint,
        domain,
        retryable,
        context,
        correlation,
        extensions,
    }
    .into())
}

fn classify_remote_connector_send_error(path: &str, err: reqwest::Error) -> ControlRequestError {
    if err.is_connect() || err.is_builder() {
        ControlRequestError::not_sent(
            path,
            format!("failed to connect for remote request {path}: {err}"),
        )
    } else {
        ControlRequestError::result_unknown(
            path,
            format!(
                "connection error waiting for remote response {path} ({err}); result is unknown"
            ),
        )
    }
}

struct ParsedHttpResponseStrict {
    status_code: u16,
    request_id: Option<String>,
    body: Vec<u8>,
    framed: bool,
}

fn parse_http_response_strict(buffer: &[u8]) -> Result<ParsedHttpResponseStrict> {
    let header_end = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response: missing header terminator"))?;
    let header_bytes = &buffer[..header_end];
    let body = &buffer[header_end + 4..];
    let header_text = std::str::from_utf8(header_bytes)
        .context("malformed HTTP response: headers are not valid UTF-8")?;
    let mut lines = header_text.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| anyhow!("malformed HTTP response: missing status line"))?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("malformed HTTP response: missing status code"))?
        .parse::<u16>()
        .context("malformed HTTP response: invalid status code")?;
    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    let mut request_id: Option<String> = None;
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        } else if let Some(value) = lower.strip_prefix("content-length:") {
            let parsed = value
                .trim()
                .parse::<usize>()
                .context("malformed HTTP response: invalid Content-Length")?;
            content_length = Some(parsed);
        } else if line
            .get(..13)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-request-id:"))
        {
            request_id = sanitize_client_request_id(&line[13..]);
        }
    }

    if chunked {
        return Ok(ParsedHttpResponseStrict {
            status_code,
            request_id,
            body: decode_chunked_body(body)?,
            framed: true,
        });
    }

    if let Some(expected_len) = content_length {
        if body.len() < expected_len {
            return Err(anyhow!(
                "unexpected EOF: truncated response body (got {} of {} bytes)",
                body.len(),
                expected_len
            ));
        }
        return Ok(ParsedHttpResponseStrict {
            status_code,
            request_id,
            body: body[..expected_len].to_vec(),
            framed: true,
        });
    }

    Ok(ParsedHttpResponseStrict {
        status_code,
        request_id,
        body: body.to_vec(),
        framed: false,
    })
}

fn parse_http_response(buffer: &[u8]) -> Result<ParsedHttpResponse> {
    let header_end = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response: missing header terminator"))?;
    let header_bytes = &buffer[..header_end];
    let body = &buffer[header_end + 4..];
    let header_text = std::str::from_utf8(header_bytes)
        .context("malformed HTTP response: headers are not valid UTF-8")?;
    let mut lines = header_text.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| anyhow!("malformed HTTP response: missing status line"))?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("malformed HTTP response: missing status code"))?
        .parse::<u16>()
        .context("malformed HTTP response: invalid status code")?;
    let mut chunked = false;
    let mut request_id = None;
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        } else if line
            .get(..13)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-request-id:"))
        {
            request_id = sanitize_client_request_id(&line[13..]);
        }
    }

    Ok(ParsedHttpResponse {
        status_code,
        request_id,
        body: if chunked {
            decode_chunked_body(body)?
        } else {
            body.to_vec()
        },
    })
}

fn decode_chunked_body(body: &[u8]) -> Result<Vec<u8>> {
    let mut cursor = 0usize;
    let mut decoded = Vec::new();

    loop {
        let size_line_end = body[cursor..]
            .windows(2)
            .position(|window| window == b"\r\n")
            .map(|offset| cursor + offset)
            .ok_or_else(|| anyhow!("malformed chunked response: missing size line terminator"))?;
        let size_line = std::str::from_utf8(&body[cursor..size_line_end])
            .context("malformed chunked response: non-utf8 size line")?;
        let size_hex = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_hex, 16)
            .with_context(|| format!("malformed chunked response: invalid size {}", size_hex))?;
        cursor = size_line_end + 2;
        if size == 0 {
            break;
        }
        let chunk_end = cursor
            .checked_add(size)
            .ok_or_else(|| anyhow!("malformed chunked response: chunk size overflow"))?;
        if chunk_end + 2 > body.len() {
            return Err(anyhow!("malformed chunked response: truncated chunk"));
        }
        decoded.extend_from_slice(&body[cursor..chunk_end]);
        if &body[chunk_end..chunk_end + 2] != b"\r\n" {
            return Err(anyhow!(
                "malformed chunked response: missing chunk terminator"
            ));
        }
        cursor = chunk_end + 2;
    }

    Ok(decoded)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod discovery_timeout_tests;

#[cfg(test)]
mod connector_call_tests;
