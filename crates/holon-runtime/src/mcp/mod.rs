//! Embedded MCP plugin host powered by `uxc-mcp`.
//!
//! Responsibilities owned by this module:
//! - Load connector instances and per-agent bindings from Holon configuration
//!   (`$HOLON_HOME/config.json`).
//! - Materialize and refresh credentials exclusively from
//!   `$HOLON_HOME/credentials.json` (never touching `~/.uxc/`).
//! - Proxy on-demand `tools/list` and `tools/call` for bound agents via
//!   `holon mcp <list|tools|call>` so agent shells never hold raw secrets.
//! - Supervise `BindingKind::McpSubscription` `poll` and `stream` workers,
//!   committing pages and checkpoints atomically into `inbox.db`.

pub mod credentials;
mod diagnosis;
mod http_catalog;
mod images;
pub mod packages;
mod prompt;
pub use prompt::invalidate_scoped_indexes;
pub mod schema;
pub mod subscriptions;
mod temp_dir;
pub mod tools;

use crate::host::RuntimeHost;
use chrono::{DateTime, Utc};
use holon_config::{
    load_persisted_config_at, persisted_config_path, BoundMcpInstanceSummary, ConnectorConfigFile,
    McpBindingError,
};
use holon_inbox::{BindingFilters, BindingStatus, BindingStopReason, NotifyPolicy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use thiserror::Error;
use tokio::{sync::Mutex as AsyncMutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uxc_mcp::{McpError, McpSessionPool, McpSessionSnapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpClientErrorKind {
    Configuration,
    Authentication,
    Timeout,
    Disconnected,
    Protocol,
    UnsupportedCapability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioLaunchFailureKind {
    MissingCommand,
    StartupOrDependencyFailed,
}

#[derive(Debug, Error)]
pub enum McpHostError {
    #[error("{0}")]
    SourceUnavailable(String),
    #[error("multiple MCP installations match event '{event_name}': {candidates:?}")]
    AmbiguousSource {
        event_name: String,
        candidates: Vec<String>,
    },
    #[error("{0}")]
    SourceConflict(String),
    #[error("{0}")]
    GrantDenied(String),
    #[error("{0}")]
    InvalidArguments(String),
    #[error("{0}")]
    UnsupportedCapability(String),
    #[error("{0}")]
    SubscriptionNotFound(String),
    #[error("{0}")]
    SessionNotFound(String),
    #[error("{message}")]
    StdioLaunchFailed {
        kind: StdioLaunchFailureKind,
        message: String,
    },
    #[error("{0}")]
    Client(#[from] McpError),
    #[error("{0}")]
    Storage(#[from] anyhow::Error),
}

impl McpHostError {
    pub fn client_error_kind(&self) -> Option<McpClientErrorKind> {
        match self {
            Self::StdioLaunchFailed {
                kind: StdioLaunchFailureKind::MissingCommand,
                ..
            } => Some(McpClientErrorKind::Configuration),
            Self::StdioLaunchFailed {
                kind: StdioLaunchFailureKind::StartupOrDependencyFailed,
                ..
            } => Some(McpClientErrorKind::Disconnected),
            Self::Client(err) => Some(match err {
                err if err.is_authentication() => McpClientErrorKind::Authentication,
                err if err.is_disconnected() => McpClientErrorKind::Disconnected,
                McpError::Configuration => McpClientErrorKind::Configuration,
                McpError::Timeout => McpClientErrorKind::Timeout,
                McpError::UnsupportedCapability => McpClientErrorKind::UnsupportedCapability,
                _ => McpClientErrorKind::Protocol,
            }),
            _ => None,
        }
    }
}

impl From<McpBindingError> for McpHostError {
    fn from(error: McpBindingError) -> Self {
        match error {
            McpBindingError::SourceUnavailable(msg) => Self::SourceUnavailable(msg),
            McpBindingError::AmbiguousSource {
                event_name,
                candidates,
            } => Self::AmbiguousSource {
                event_name,
                candidates,
            },
            McpBindingError::GrantDenied(msg) => Self::GrantDenied(msg),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpToolSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpToolListResult {
    pub connector_id: String,
    pub tools: Vec<McpToolSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpToolCallOutcome {
    pub connector_id: String,
    pub tool_name: String,
    pub is_error: bool,
    pub content: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpInstallationListResult {
    pub agent_id: String,
    pub items: Vec<BoundMcpInstanceSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct McpSessionInfo {
    pub session_key: String,
    pub connector_id: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<u32>,
    pub idle: bool,
    pub in_flight: bool,
    pub idle_ttl_secs: u64,
    pub idle_for_secs: u64,
    pub last_activity_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive_keys: Vec<String>,
    pub reuse_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConnectorSessionListResult {
    pub connector_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub items: Vec<McpSessionInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConnectorSessionKillResult {
    pub connector_id: String,
    pub session_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<u32>,
    pub killed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConnectorSessionRestartResult {
    pub connector_id: String,
    pub evicted_pooled_sessions: usize,
    pub stopped_subscription_workers: usize,
    pub restarted_subscription_workers: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpDeliveryPreference {
    #[default]
    Auto,
    Poll,
    #[serde(alias = "push")]
    Stream,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct McpSubscriptionAddRequest {
    pub event_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    #[serde(default)]
    pub arguments: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<NotifyPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_window_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hold_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<McpDeliveryPreference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retire_on_terminal: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<BindingFilters>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpSubscriptionSummary {
    pub binding_id: String,
    pub owner_agent_id: String,
    pub connector_id: String,
    pub event_name: String,
    pub arguments: Map<String, Value>,
    pub delivery_mode: String,
    pub status: BindingStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<BindingStopReason>,
    pub generation: u64,
    pub notify_policy: NotifyPolicy,
    pub quiet_window_ms: u64,
    pub max_hold_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<BindingFilters>,
    pub retire_on_terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_checkpoint: Option<String>,
    pub gap_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpSubscriptionDiagnosticItem {
    pub binding_id: String,
    pub generation: u64,
    pub status: BindingStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<BindingStopReason>,
    pub has_checkpoint: bool,
    pub gap_detected: bool,
    pub diagnosis: McpSubscriptionDiagnosis,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpSubscriptionDiagnosis {
    pub reason_code: McpSubscriptionReasonCode,
    pub automatic_recovery: McpSubscriptionRecovery,
    pub next_step: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild_guidance: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpSubscriptionReasonCode {
    Healthy,
    Opening,
    RetiredOnTerminal,
    Expired,
    AuthorizationRevoked,
    Revoked,
    InvalidConfiguration,
    MissingReference,
    CredentialsUnavailable,
    TemporaryNetworkFailure,
    UpstreamConflict,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpSubscriptionRecovery {
    NotNeeded,
    Possible,
    NotPossible,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpSubscriptionAddResult {
    pub binding_id: String,
    pub connector_id: String,
    pub event_name: String,
    pub delivery_mode: String,
    pub status: BindingStatus,
    pub generation: u64,
    pub start_position: u64,
    pub created: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpSubscriptionRemoveResult {
    pub binding_id: String,
    pub owner_agent_id: String,
    pub status: BindingStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<BindingStopReason>,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExclusiveCollectionPath {
    ResolveCollect,
    StandardPush,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PersistedExclusiveSubscriptionMetadata {
    pub exclusive_host_key: String,
    pub stream_key: String,
    pub trusted_provider_id: String,
    pub recovery_mode: String,
    pub intake_scope_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_path: Option<ExclusiveCollectionPath>,
    /// Preserves any Telegram `pollIntervalSecs` stripped during Collect -> Push
    /// migration so an explicit Push -> Collect rollback restores it cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_migration_poll_interval_secs: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PersistedMcpSubscriptionConfig {
    pub connector_id: String,
    pub event_name: String,
    #[serde(default)]
    pub arguments: Map<String, Value>,
    pub delivery_mode: String,
    #[serde(default = "default_true")]
    pub retire_on_terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<BindingFilters>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<PersistedExclusiveSubscriptionMetadata>,
}

impl PersistedMcpSubscriptionConfig {
    pub(crate) fn exclusive_collection_path(&self) -> Option<ExclusiveCollectionPath> {
        self.exclusive.as_ref().map(|meta| {
            meta.collection_path
                .unwrap_or(ExclusiveCollectionPath::ResolveCollect)
        })
    }

    pub(crate) fn is_exclusive_push(&self) -> bool {
        self.exclusive_collection_path() == Some(ExclusiveCollectionPath::StandardPush)
    }
}

fn default_true() -> bool {
    true
}

pub(crate) struct ActiveWorker {
    pub owner_agent_id: String,
    pub connector_id: String,
    pub generation: u64,
    pub config_snapshot: serde_json::Value,
    pub cancel: CancellationToken,
    pub handle: JoinHandle<()>,
}

pub(crate) const MCP_SESSION_REAPER_INTERVAL: Duration = Duration::from_secs(30);

/// Host-owned registry of active MCP subscription workers, pooled tool sessions,
/// and credential I/O lock.
pub(crate) struct McpHostState {
    pub(crate) credential_lock: credentials::CredentialLock,
    pub(crate) worker_lifecycle_lock: AsyncMutex<()>,
    pub(crate) workers: Mutex<HashMap<String, ActiveWorker>>,
    pub(crate) replayable_streams: subscriptions::ReplayableStreams,
    pub(crate) server_host: subscriptions::McpServerHost,
    pub(crate) exclusive_coordinator: subscriptions::exclusive_lease::ExclusiveCollectorCoordinator,
    pub(crate) exclusive: subscriptions::ExclusiveDispatcher,
    pub(crate) admission_lock: Mutex<()>,
    pub(crate) shutdown_token: CancellationToken,
    pub(crate) session_pool: McpSessionPool,
    pub(crate) session_reaper: Mutex<Option<JoinHandle<()>>>,
}

impl Default for McpHostState {
    fn default() -> Self {
        Self::with_admission(
            subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy::deny_all(),
        )
    }
}

impl McpHostState {
    pub(crate) fn for_home(home_dir: &std::path::Path) -> Self {
        let admission = load_persisted_exclusive_push_admission(home_dir)
            .unwrap_or_else(subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy::deny_all);
        Self::with_admission(admission)
    }

    fn with_admission(
        admission: subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy,
    ) -> Self {
        let exclusive_coordinator =
            subscriptions::exclusive_lease::ExclusiveCollectorCoordinator::default();
        let mut tuning = subscriptions::server_host::ServerHostTuning::default();
        tuning.exclusive_push_admission = admission;
        let server_host = subscriptions::McpServerHost::with_exclusive_coordinator(
            Arc::new(subscriptions::server_host::UxcEventServerFactory),
            tuning,
            exclusive_coordinator.clone(),
        );
        Self {
            credential_lock: Arc::new(AsyncMutex::new(HashMap::new())),
            worker_lifecycle_lock: AsyncMutex::new(()),
            workers: Mutex::new(HashMap::new()),
            replayable_streams: Default::default(),
            server_host,
            exclusive_coordinator,
            exclusive: Default::default(),
            admission_lock: Mutex::new(()),
            shutdown_token: CancellationToken::new(),
            session_pool: McpSessionPool::new(),
            session_reaper: Mutex::new(None),
        }
    }
}

const EXCLUSIVE_PUSH_ADMISSION_FILE: &str = "mcp-exclusive-push-admission.json";

pub(crate) fn exclusive_push_admission_path(home_dir: &std::path::Path) -> std::path::PathBuf {
    home_dir.join(EXCLUSIVE_PUSH_ADMISSION_FILE)
}

/// Load the persisted opt-in exclusive Push admission policy from `$HOLON_HOME`.
/// Returns `None` when the file does not exist; fails closed to `deny_all()` if
/// the file exists but cannot be read or parsed.
pub(crate) fn load_persisted_exclusive_push_admission(
    home_dir: &std::path::Path,
) -> Option<subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy> {
    let path = exclusive_push_admission_path(home_dir);
    match std::fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str(&raw) {
            Ok(policy) => Some(policy),
            Err(_) => {
                Some(subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy::deny_all())
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy::deny_all()),
    }
}

/// Atomically persist the opt-in exclusive Push admission policy under
/// `$HOLON_HOME` so migrated `StandardPush` bindings survive daemon restarts
/// and live policy revocations take effect immediately.
pub(crate) fn save_persisted_exclusive_push_admission(
    home_dir: &std::path::Path,
    policy: subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy,
) -> Result<(), McpHostError> {
    std::fs::create_dir_all(home_dir).map_err(|e| McpHostError::Storage(e.into()))?;
    let path = exclusive_push_admission_path(home_dir);
    let tmp = home_dir.join(format!(
        ".{EXCLUSIVE_PUSH_ADMISSION_FILE}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let payload =
        serde_json::to_vec_pretty(&policy).map_err(|e| McpHostError::Storage(e.into()))?;
    std::fs::write(&tmp, payload).map_err(|e| McpHostError::Storage(e.into()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        McpHostError::Storage(e.into())
    })?;
    Ok(())
}

/// Return the authoritative in-process exclusive Push admission policy for
/// `host`. Loaded once from `$HOLON_HOME/mcp-exclusive-push-admission.json` on
/// host startup (defaulting fail-closed to `deny_all()`) and updated atomically
/// by [`RuntimeHost::mcp_try_set_exclusive_push_admission`], avoiding hot-path
/// disk reads on every stream commit and ensuring revocation stays fail-closed
/// even when disk writes fail.
pub(crate) fn effective_exclusive_push_admission(
    host: &RuntimeHost,
) -> subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy {
    host.inner
        .mcp_host
        .server_host
        .tuning()
        .exclusive_push_admission
}

impl McpHostState {
    /// Start the periodic idle reaper lazily on first pooled tool request.
    pub(crate) fn ensure_session_reaper_started(&self) {
        if self.shutdown_token.is_cancelled() {
            return;
        }
        let mut guard = self.session_reaper.lock().unwrap();
        if guard.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return;
        }
        *guard = Some(
            self.session_pool
                .start_idle_reaper(MCP_SESSION_REAPER_INTERVAL),
        );
    }
}

/// Load the effective `ConnectorConfigFile` for `host`.
///
/// Treats an existing persisted `$HOLON_HOME/config.json` as authoritative so
/// operator revocations or installation removals take effect immediately without
/// falling back to stale startup grants/installations in `AppConfig`. Falls back
/// to `host.config().stored_config.connectors` only when `config.json` does not exist
/// (for example in in-memory unit tests).
pub(crate) fn load_effective_mcp_config(
    host: &RuntimeHost,
) -> Result<ConnectorConfigFile, McpHostError> {
    let path = persisted_config_path(&host.config().home_dir);
    if !path
        .try_exists()
        .map_err(|error| McpHostError::Storage(error.into()))?
    {
        return Ok(host.config().stored_config.connectors.clone());
    }
    let cfg = load_persisted_config_at(&path).map_err(McpHostError::Storage)?;
    Ok(cfg.connectors)
}

impl RuntimeHost {
    pub(crate) fn mcp_prompt_usage(
        &self,
        agent_id: &str,
        agent_home: &std::path::Path,
        available_tools: &[crate::tool::ToolSpec],
    ) -> Option<String> {
        let has_shell = available_tools
            .iter()
            .any(|tool| tool.name == "ExecCommand");
        prompt::render(
            &self.config().home_dir,
            agent_home,
            agent_id,
            has_shell,
            || load_effective_mcp_config(self).unwrap_or_default(),
        )
    }

    pub fn mcp_list_installations(
        &self,
        agent_id: &str,
    ) -> Result<McpInstallationListResult, McpHostError> {
        tools::list_installations(self, agent_id)
    }

    pub async fn mcp_list_tools(
        &self,
        agent_id: &str,
        connector_id: &str,
    ) -> Result<McpToolListResult, McpHostError> {
        tools::list_tools(self, agent_id, connector_id).await
    }

    pub async fn mcp_call_tool(
        &self,
        agent_id: &str,
        connector_id: &str,
        tool_name: &str,
        arguments: Option<Value>,
    ) -> Result<McpToolCallOutcome, McpHostError> {
        crate::ids::validate_agent_id_format(agent_id)
            .map_err(|error| McpHostError::InvalidArguments(error.to_string()))?;
        let mut outcome =
            tools::call_tool(self, agent_id, connector_id, tool_name, arguments).await?;
        images::save_image_content(&self.agent_data_dir(agent_id), &mut outcome.content)?;
        Ok(outcome)
    }

    pub async fn mcp_add_subscription(
        &self,
        agent_id: &str,
        request: McpSubscriptionAddRequest,
    ) -> Result<McpSubscriptionAddResult, McpHostError> {
        subscriptions::add_subscription(self, agent_id, request).await
    }

    pub async fn mcp_list_subscriptions(
        &self,
        agent_id: &str,
    ) -> Result<Vec<McpSubscriptionSummary>, McpHostError> {
        subscriptions::list_subscriptions(self, agent_id).await
    }

    pub async fn mcp_subscription_status(
        &self,
        agent_id: &str,
        binding_id: &str,
    ) -> Result<McpSubscriptionSummary, McpHostError> {
        subscriptions::subscription_status(self, agent_id, binding_id).await
    }

    pub async fn mcp_subscription_diagnostics(
        &self,
        agent_id: &str,
        binding_id: Option<&str>,
    ) -> Result<Vec<McpSubscriptionDiagnosticItem>, McpHostError> {
        subscriptions::diagnostics(self, agent_id, binding_id).await
    }

    pub async fn mcp_remove_subscription(
        &self,
        agent_id: &str,
        binding_id: &str,
    ) -> Result<McpSubscriptionRemoveResult, McpHostError> {
        subscriptions::remove_subscription(self, agent_id, binding_id).await
    }

    pub async fn mcp_pause_subscription(
        &self,
        agent_id: &str,
        binding_id: &str,
    ) -> Result<McpSubscriptionSummary, McpHostError> {
        subscriptions::pause_subscription(self, agent_id, binding_id).await
    }

    pub async fn mcp_resume_subscription(
        &self,
        agent_id: &str,
        binding_id: &str,
    ) -> Result<McpSubscriptionSummary, McpHostError> {
        subscriptions::resume_subscription(self, agent_id, binding_id).await
    }

    /// Return sanitized daemon-wide diagnostics for exclusive single-consumer
    /// event sources (never includes credentials, raw errors, cursors, or
    /// event payloads).
    pub async fn mcp_exclusive_source_diagnostics(
        &self,
    ) -> Result<holon_client::wire::ExclusiveEventSourcesStatus, McpHostError> {
        subscriptions::exclusive_source_diagnostics(self).await
    }

    /// Configure explicit opt-in admission policy for exclusive standard Push
    /// sources (defaults to denying all; intended for isolated verification
    /// and explicitly approved cutovers). Persists atomically under
    /// `$HOLON_HOME` and fails closed on write errors: tightening/revocation
    /// always takes immediate in-process effect while widening is refused if
    /// persistence fails.
    pub fn mcp_try_set_exclusive_push_admission(
        &self,
        policy: subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy,
    ) -> Result<(), McpHostError> {
        let _guard = self.inner.mcp_host.admission_lock.lock().unwrap();
        match save_persisted_exclusive_push_admission(&self.config().home_dir, policy) {
            Ok(()) => {
                self.inner
                    .mcp_host
                    .server_host
                    .set_exclusive_push_admission(policy);
                Ok(())
            }
            Err(err) => {
                // Fail-closed: always apply any tightening/revocation in-memory
                // immediately, and never widen admission if persistence failed.
                let current = self
                    .inner
                    .mcp_host
                    .server_host
                    .tuning()
                    .exclusive_push_admission;
                let tightened = subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy {
                    allow_telegram: current.allow_telegram && policy.allow_telegram,
                    allow_feishu: current.allow_feishu && policy.allow_feishu,
                };
                self.inner
                    .mcp_host
                    .server_host
                    .set_exclusive_push_admission(tightened);
                Err(err)
            }
        }
    }

    /// Persist the current authoritative in-memory exclusive Push admission
    /// policy if (and only if) it still admits `source_kind`. Serialized under
    /// `admission_lock` so a concurrent operator revocation/tightening can
    /// never be overwritten by a stale preflight snapshot.
    pub(crate) fn mcp_persist_exclusive_push_admission_if_allowed(
        &self,
        source_kind: subscriptions::exclusive_identity::ExclusivePushSourceKind,
    ) -> Result<(), McpHostError> {
        let _guard = self.inner.mcp_host.admission_lock.lock().unwrap();
        let current = effective_exclusive_push_admission(self);
        let allowed = match source_kind {
            subscriptions::exclusive_identity::ExclusivePushSourceKind::Telegram => {
                current.allows_telegram()
            }
            subscriptions::exclusive_identity::ExclusivePushSourceKind::Feishu => {
                current.allows_feishu()
            }
        };
        if !allowed {
            return Err(McpHostError::GrantDenied(format!(
                "exclusive Push admission for {} was revoked during migration",
                source_kind.trusted_provider_id()
            )));
        }
        save_persisted_exclusive_push_admission(&self.config().home_dir, current)
    }

    /// Convenience wrapper around [`Self::mcp_try_set_exclusive_push_admission`]
    /// preserving the fail-closed in-process tightening semantics.
    pub fn mcp_set_exclusive_push_admission(
        &self,
        policy: subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy,
    ) {
        let _ = self.mcp_try_set_exclusive_push_admission(policy);
    }

    /// Return a handle to the managed [`subscriptions::McpServerHost`] for
    /// secret-free snapshots and isolated verification tuning.
    pub fn mcp_server_host(&self) -> subscriptions::McpServerHost {
        self.inner.mcp_host.server_host.clone()
    }

    /// Return a secret-free snapshot of the shared exclusive collector
    /// coordinator (covering both legacy Collect and standard Push leases).
    pub fn mcp_exclusive_coordinator_snapshot(
        &self,
    ) -> Vec<subscriptions::exclusive_lease::ExclusiveCoordinatorSlotSnapshot> {
        self.inner.mcp_host.exclusive_coordinator.snapshot()
    }

    /// Return a clone of the shared exclusive collector coordinator (used in
    /// isolated fault-injection and stop-unconfirmed verification).
    pub fn mcp_exclusive_coordinator(
        &self,
    ) -> subscriptions::exclusive_lease::ExclusiveCollectorCoordinator {
        self.inner.mcp_host.exclusive_coordinator.clone()
    }

    /// Explicitly establish a fresh live baseline (`cursor: None`) for a
    /// degraded subscription ONLY after a sanitized gap has been durably
    /// persisted in `inbox.db`.
    pub async fn mcp_reestablish_subscription_baseline(
        &self,
        agent_id: &str,
        binding_id: &str,
    ) -> Result<McpSubscriptionSummary, McpHostError> {
        subscriptions::exclusive_migration::reestablish_subscription_baseline(
            self, agent_id, binding_id,
        )
        .await
    }

    /// Explicitly migrate legacy Resolve/Collect bindings for `connector_id`
    /// to standard Push with confirmed stop, preserved pending deliveries,
    /// identity/authorization recheck, and poll-parameter cleanup.
    pub async fn mcp_migrate_exclusive_connector_to_push(
        &self,
        connector_id: &str,
    ) -> Result<subscriptions::exclusive_migration::ExclusiveMigrationReport, McpHostError> {
        subscriptions::exclusive_migration::migrate_exclusive_connector_to_push(self, connector_id)
            .await
    }

    /// Explicitly roll back standard Push bindings for `connector_id` to a
    /// matching legacy Resolve/Collect version after confirming Push stop.
    pub async fn mcp_rollback_exclusive_connector_to_collect(
        &self,
        connector_id: &str,
    ) -> Result<subscriptions::exclusive_migration::ExclusiveRollbackReport, McpHostError> {
        subscriptions::exclusive_migration::rollback_exclusive_connector_to_collect(
            self,
            connector_id,
        )
        .await
    }

    /// Resume persisted non-revoked MCP subscriptions after host startup.
    pub fn spawn_mcp_subscriptions(&self) {
        subscriptions::spawn_persisted_subscriptions(self);
    }

    /// Evict all `per_agent` pooled MCP tool sessions owned by `agent_id`.
    pub async fn evict_agent_mcp_sessions(&self, agent_id: &str) -> usize {
        let prefix = tools::agent_session_prefix(agent_id);
        self.inner
            .mcp_host
            .session_pool
            .evict_matching(|key| key.starts_with(&prefix))
            .await
    }

    /// Reap any idle pooled MCP tool sessions whose `idle_ttl_secs` has elapsed.
    pub async fn mcp_reap_idle_sessions(&self) -> usize {
        self.inner.mcp_host.session_pool.reap_idle().await
    }

    /// Return a secret-free snapshot of currently pooled MCP tool sessions.
    pub async fn mcp_list_sessions(&self) -> Vec<McpSessionSnapshot> {
        self.inner.mcp_host.session_pool.list_sessions().await
    }

    /// List active pooled MCP tool sessions belonging to `connector_id`,
    /// optionally filtered by an explicit `agent_id`.
    pub async fn mcp_list_connector_sessions(
        &self,
        connector_id: &str,
        agent_id: Option<&str>,
    ) -> Result<McpConnectorSessionListResult, McpHostError> {
        tools::list_connector_sessions(self, connector_id, agent_id).await
    }

    /// Terminate one active pooled MCP tool session owned by `connector_id`.
    pub async fn mcp_kill_connector_session(
        &self,
        connector_id: &str,
        session_key: &str,
    ) -> Result<McpConnectorSessionKillResult, McpHostError> {
        tools::kill_connector_session(self, connector_id, session_key).await
    }

    /// Evict all pooled MCP tool sessions for `connector_id` and cancel/rebuild
    /// all active subscription poll/stream workers for `connector_id`,
    /// preserving binding generation, remote checkpoints, and connector config.
    pub async fn mcp_restart_connector_sessions(
        &self,
        connector_id: &str,
    ) -> Result<McpConnectorSessionRestartResult, McpHostError> {
        let connector_id = tools::validate_connector_id(connector_id)?;
        let cfg = load_effective_mcp_config(self)?;
        let installation = cfg.instances.get(connector_id).ok_or_else(|| {
            McpHostError::SourceUnavailable(format!("unknown connector '{connector_id}'"))
        })?;
        let lifecycle = self.inner.mcp_host.worker_lifecycle_lock.lock().await;
        let evicted_pooled_sessions = tools::evict_installation_sessions(self, connector_id).await;
        let (stopped_subscription_workers, restarted_subscription_workers) =
            subscriptions::restart_connector_subscriptions_locked(
                self,
                connector_id,
                installation.enabled && installation.transport.launch_permitted(),
                &lifecycle,
            )
            .await?;
        Ok(McpConnectorSessionRestartResult {
            connector_id: connector_id.to_string(),
            evicted_pooled_sessions,
            stopped_subscription_workers,
            restarted_subscription_workers,
        })
    }

    /// Stop all MCP subscription workers and evict `per_agent` pooled tool
    /// sessions belonging to `agent_id` (used during agent deletion so workers
    /// stop and stdio children are reaped promptly).
    pub async fn cancel_agent_mcp_subscriptions(&self, agent_id: &str) {
        subscriptions::cancel_agent_subscriptions(self, agent_id).await;
        let _ = self.evict_agent_mcp_sessions(agent_id).await;
    }

    /// Stop all active MCP subscription workers, halt the session pool idle
    /// reaper, and close all pooled tool sessions cleanly.
    pub async fn shutdown_mcp_host(&self) {
        subscriptions::shutdown_all(self).await;
        let reaper = self.inner.mcp_host.session_reaper.lock().unwrap().take();
        if let Some(handle) = reaper {
            handle.abort();
            let _ = handle.await;
        }
        self.inner.mcp_host.session_pool.shutdown().await;
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod exclusive_transport_tests;
