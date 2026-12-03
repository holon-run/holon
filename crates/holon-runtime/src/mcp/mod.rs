//! Embedded MCP plugin host powered by `uxc-mcp`.
//!
//! Responsibilities owned by this module:
//! - Load MCP installation definitions and per-agent operator grants from Holon
//!   configuration (`$HOLON_HOME/config.toml`).
//! - Materialize and refresh credentials exclusively from
//!   `$HOLON_HOME/credentials.json` (never touching `~/.uxc/`).
//! - Proxy on-demand `tools/list` and `tools/call` for granted agents via
//!   `holon mcp <list|tools|call>` so agent shells never hold raw secrets.
//! - Supervise `BindingKind::McpSubscription` `poll` and `stream` workers,
//!   committing pages and checkpoints atomically into `inbox.db`.

pub mod credentials;
pub mod subscriptions;
pub mod tools;

use crate::host::RuntimeHost;
use chrono::{DateTime, Utc};
use holon_config::{
    load_persisted_config_at, persisted_config_path, GrantedMcpInstallationSummary, McpConfigFile,
    McpGrantError,
};
use holon_inbox::{BindingStatus, NotifyPolicy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};
use thiserror::Error;
use tokio::{sync::Mutex as AsyncMutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uxc_mcp::McpError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpClientErrorKind {
    Configuration,
    Authentication,
    Timeout,
    Disconnected,
    Protocol,
    UnsupportedCapability,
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
    GrantDenied(String),
    #[error("{0}")]
    InvalidArguments(String),
    #[error("{0}")]
    UnsupportedCapability(String),
    #[error("{0}")]
    SubscriptionNotFound(String),
    #[error("{0}")]
    Client(#[from] McpError),
    #[error("{0}")]
    Storage(#[from] anyhow::Error),
}

impl McpHostError {
    pub fn client_error_kind(&self) -> Option<McpClientErrorKind> {
        let Self::Client(err) = self else {
            return None;
        };
        Some(match err {
            McpError::Configuration => McpClientErrorKind::Configuration,
            McpError::Authentication => McpClientErrorKind::Authentication,
            McpError::Timeout => McpClientErrorKind::Timeout,
            McpError::Disconnected => McpClientErrorKind::Disconnected,
            McpError::Protocol { .. } => McpClientErrorKind::Protocol,
            McpError::UnsupportedCapability => McpClientErrorKind::UnsupportedCapability,
            _ => McpClientErrorKind::Protocol,
        })
    }
}

impl From<McpGrantError> for McpHostError {
    fn from(error: McpGrantError) -> Self {
        match error {
            McpGrantError::SourceUnavailable(msg) => Self::SourceUnavailable(msg),
            McpGrantError::AmbiguousSource {
                event_name,
                candidates,
            } => Self::AmbiguousSource {
                event_name,
                candidates,
            },
            McpGrantError::GrantDenied(msg) => Self::GrantDenied(msg),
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
    pub installation_id: String,
    pub tools: Vec<McpToolSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpToolCallOutcome {
    pub installation_id: String,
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
    pub items: Vec<GrantedMcpInstallationSummary>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpDeliveryPreference {
    #[default]
    Auto,
    Poll,
    Stream,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct McpSubscriptionAddRequest {
    pub event_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<String>,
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
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpSubscriptionSummary {
    pub binding_id: String,
    pub owner_agent_id: String,
    pub installation_id: String,
    pub event_name: String,
    pub arguments: Map<String, Value>,
    pub delivery_mode: String,
    pub status: BindingStatus,
    pub generation: u64,
    pub notify_policy: NotifyPolicy,
    pub quiet_window_ms: u64,
    pub max_hold_ms: u64,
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
pub struct McpSubscriptionAddResult {
    pub binding_id: String,
    pub installation_id: String,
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
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PersistedMcpSubscriptionConfig {
    pub installation_id: String,
    pub event_name: String,
    #[serde(default)]
    pub arguments: Map<String, Value>,
    pub delivery_mode: String,
    #[serde(default = "default_true")]
    pub retire_on_terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

fn default_true() -> bool {
    true
}

pub(crate) struct ActiveWorker {
    pub owner_agent_id: String,
    pub generation: u64,
    pub cancel: CancellationToken,
    pub handle: JoinHandle<()>,
}

/// Host-owned registry of active MCP subscription workers and credential I/O lock.
pub(crate) struct McpHostState {
    pub(crate) credential_lock: Arc<AsyncMutex<()>>,
    pub(crate) workers: Mutex<HashMap<String, ActiveWorker>>,
    pub(crate) shutdown_token: CancellationToken,
}

impl Default for McpHostState {
    fn default() -> Self {
        Self {
            credential_lock: Arc::new(AsyncMutex::new(())),
            workers: Mutex::new(HashMap::new()),
            shutdown_token: CancellationToken::new(),
        }
    }
}

/// Load the effective `McpConfigFile` for `host`.
///
/// Prefers the persisted `$HOLON_HOME/config.toml` when it contains MCP
/// configuration so operator edits take effect without rebuilding `AppConfig`,
/// falling back to `host.config().stored_config.mcp` (used in unit tests).
pub(crate) fn load_effective_mcp_config(host: &RuntimeHost) -> Result<McpConfigFile, McpHostError> {
    let home_dir = &host.config().home_dir;
    let persisted = load_persisted_mcp_config(home_dir)?;
    if !persisted.is_empty() {
        Ok(persisted)
    } else {
        Ok(host.config().stored_config.mcp.clone())
    }
}

fn load_persisted_mcp_config(home_dir: &Path) -> Result<McpConfigFile, McpHostError> {
    let path = persisted_config_path(home_dir);
    if !path.exists() {
        return Ok(McpConfigFile::default());
    }
    let cfg = load_persisted_config_at(&path).map_err(McpHostError::Storage)?;
    Ok(cfg.mcp)
}

impl RuntimeHost {
    pub fn mcp_list_installations(
        &self,
        agent_id: &str,
    ) -> Result<McpInstallationListResult, McpHostError> {
        tools::list_installations(self, agent_id)
    }

    pub async fn mcp_list_tools(
        &self,
        agent_id: &str,
        installation_id: &str,
    ) -> Result<McpToolListResult, McpHostError> {
        tools::list_tools(self, agent_id, installation_id).await
    }

    pub async fn mcp_call_tool(
        &self,
        agent_id: &str,
        installation_id: &str,
        tool_name: &str,
        arguments: Option<Value>,
    ) -> Result<McpToolCallOutcome, McpHostError> {
        tools::call_tool(self, agent_id, installation_id, tool_name, arguments).await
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

    pub async fn mcp_remove_subscription(
        &self,
        agent_id: &str,
        binding_id: &str,
    ) -> Result<McpSubscriptionRemoveResult, McpHostError> {
        subscriptions::remove_subscription(self, agent_id, binding_id).await
    }

    /// Resume persisted non-revoked MCP subscriptions after host startup.
    pub fn spawn_mcp_subscriptions(&self) {
        subscriptions::spawn_persisted_subscriptions(self);
    }

    /// Stop all MCP subscription workers belonging to `agent_id` (used during
    /// agent deletion so workers stop and stdio children are reaped promptly).
    pub async fn cancel_agent_mcp_subscriptions(&self, agent_id: &str) {
        subscriptions::cancel_agent_subscriptions(self, agent_id).await;
    }

    /// Stop all active MCP subscription workers and await clean child reap.
    pub async fn shutdown_mcp_host(&self) {
        subscriptions::shutdown_all(self).await;
    }
}
