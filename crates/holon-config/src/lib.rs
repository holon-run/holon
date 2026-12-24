//! Persisted Holon configuration and model route resolution.

use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Context, Result};
use http::{HeaderName, HeaderValue, Method};
use serde::{de::Error as DeError, Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use holon_domain::{
    CommandTaskOutputPolicy, ContextBudgetOverrides, ContextConfig, ViewImageSelectedMode,
    ViewImageVisionCandidate, ViewImageVisionSelection, DEFAULT_TOOL_OUTPUT_TOKENS,
    MAX_TOOL_OUTPUT_TOKENS,
};
use holon_model_catalog::{
    BuiltInModelCatalog, BuiltInModelMetadata, ModelRouteRuntimeOverride, ModelRuntimeOverride,
    ResolvedRuntimeModelPolicy,
};
use holon_provider::{
    auth::{codex_cli_auth_file_exists, load_codex_cli_credential},
    provider::ProviderNativeWebSearchKind,
};
use holon_storage::{
    retention_config::*, DEFAULT_ORDINARY_MAX_CONNECTIONS, DEFAULT_PREPARATION_MAX_CONNECTIONS,
};

pub mod authentication;
pub mod web_config;
use authentication::{AuthenticationMode, SessionPolicy};
use web_config::{
    WebFetchConfig, WebProviderKind, WebProviderLimitsConfig, WebSearchConfig, WebSearchMode,
};

mod builtin_providers;
mod claude_settings;
mod credentials;
mod file;
mod mcp;
mod models;
mod persistence;
mod profiles;
mod provider_discovery;
mod provider_headers;
mod providers;
mod schema;
mod service_tier;
mod web;

pub use builtin_providers::*;
pub use claude_settings::*;
pub use credentials::*;
pub use file::*;
pub use mcp::*;
pub use models::*;
pub use persistence::*;
pub use profiles::*;
pub use provider_discovery::*;
pub use provider_headers::*;
pub use providers::*;
pub use schema::*;
pub use service_tier::*;
pub use web::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AltScreenMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl AltScreenMode {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => Err(anyhow!(
                "invalid alternate screen mode {other}; expected auto|always|never"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

pub fn default_holon_home() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    Path::new(&home).join(".holon")
}

pub fn default_user_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .filter(|path| !path.as_os_str().is_empty())
        })
        .or_else(|| {
            let drive = env::var_os("HOMEDRIVE")?;
            let path = env::var_os("HOMEPATH")?;
            let joined = PathBuf::from(drive).join(path);
            (!joined.as_os_str().is_empty()).then_some(joined)
        })
}

pub fn default_codex_home() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    Path::new(&home).join(".codex")
}

#[doc(hidden)]
pub fn resolve_anthropic_context_management_config() -> Result<AnthropicContextManagementConfig> {
    resolve_anthropic_context_management_config_with_defaults(
        default_anthropic_runtime_cache_strategy(),
        true,
    )
}

#[doc(hidden)]
pub fn resolve_anthropic_compatible_context_management_config(
) -> Result<AnthropicContextManagementConfig> {
    resolve_anthropic_context_management_config_with_defaults(
        default_anthropic_runtime_cache_strategy(),
        false,
    )
}

fn resolve_anthropic_context_management_config_with_defaults(
    default_cache_strategy: AnthropicCacheStrategy,
    auto_prompt_cache_betas: bool,
) -> Result<AnthropicContextManagementConfig> {
    let enabled = match env::var("HOLON_ANTHROPIC_CONTEXT_MANAGEMENT").ok() {
        Some(value) => parse_bool_value(&value)
            .map_err(|_| anyhow!("HOLON_ANTHROPIC_CONTEXT_MANAGEMENT expects a boolean"))?
            .ok_or_else(|| anyhow!("HOLON_ANTHROPIC_CONTEXT_MANAGEMENT expects a boolean"))?,
        None => false,
    };
    let trigger_input_tokens = env::var("HOLON_ANTHROPIC_CONTEXT_MANAGEMENT_TRIGGER_INPUT_TOKENS")
        .ok()
        .map(|value| {
            parse_positive_u32_key(
                "HOLON_ANTHROPIC_CONTEXT_MANAGEMENT_TRIGGER_INPUT_TOKENS",
                &value,
            )
        })
        .transpose()?
        .unwrap_or(100_000);
    let keep_recent_tool_uses =
        env::var("HOLON_ANTHROPIC_CONTEXT_MANAGEMENT_KEEP_RECENT_TOOL_USES")
            .ok()
            .map(|value| {
                parse_positive_u32_key(
                    "HOLON_ANTHROPIC_CONTEXT_MANAGEMENT_KEEP_RECENT_TOOL_USES",
                    &value,
                )
            })
            .transpose()?
            .unwrap_or(3);
    let clear_at_least_input_tokens =
        env::var("HOLON_ANTHROPIC_CONTEXT_MANAGEMENT_CLEAR_AT_LEAST_INPUT_TOKENS")
            .ok()
            .map(|value| {
                parse_positive_u32_key(
                    "HOLON_ANTHROPIC_CONTEXT_MANAGEMENT_CLEAR_AT_LEAST_INPUT_TOKENS",
                    &value,
                )
            })
            .transpose()?;
    let cache_strategy = env::var("HOLON_ANTHROPIC_CACHE_STRATEGY")
        .ok()
        .map(|value| parse_anthropic_cache_strategy_env(&value))
        .transpose()?
        .unwrap_or(default_cache_strategy);
    let betas_env = env::var("HOLON_ANTHROPIC_BETAS").ok();
    let betas = match betas_env {
        Some(value) => parse_comma_separated_values(&value),
        None if auto_prompt_cache_betas
            && cache_strategy == AnthropicCacheStrategy::ClaudeCodePromptCache =>
        {
            vec![
                "claude-code-20250219".to_string(),
                "prompt-caching-scope-2026-01-05".to_string(),
            ]
        }
        None => Vec::new(),
    };

    Ok(AnthropicContextManagementConfig {
        enabled,
        trigger_input_tokens,
        keep_recent_tool_uses,
        clear_at_least_input_tokens,
        cache_strategy,
        betas,
        cache_capabilities: AnthropicCacheCapabilities::default(),
    })
}

fn default_anthropic_runtime_cache_strategy() -> AnthropicCacheStrategy {
    AnthropicCacheStrategy::ClaudeCodePromptCache
}

#[doc(hidden)]
pub fn parse_anthropic_cache_strategy_env(raw_value: &str) -> Result<AnthropicCacheStrategy> {
    if raw_value.trim().is_empty() {
        return Ok(default_anthropic_runtime_cache_strategy());
    }
    parse_anthropic_cache_strategy(raw_value)
}

#[doc(hidden)]
pub fn parse_anthropic_cache_strategy(raw_value: &str) -> Result<AnthropicCacheStrategy> {
    match raw_value.trim().to_ascii_lowercase().as_str() {
        "messages_native" | "messages-native" | "native" | "current" => {
            Ok(AnthropicCacheStrategy::MessagesNative)
        }
        "claude_code_prompt_cache"
        | "claude-code-prompt-cache"
        | "claude_cli_like"
        | "claude-cli-like"
        | "claude" => {
            Ok(AnthropicCacheStrategy::ClaudeCodePromptCache)
        }
        _ => Err(anyhow!(
            "HOLON_ANTHROPIC_CACHE_STRATEGY expects messages_native, claude_code_prompt_cache, or a legacy alias"
        )),
    }
}

pub const DEFAULT_X_SEARCH_MODEL: &str = "grok-4.3";
pub const DEFAULT_X_SEARCH_TIMEOUT_SECONDS: u64 = 60;

pub const DEFAULT_DAEMON_DISK_MONITOR_ENABLED: bool = true;
pub const DEFAULT_DAEMON_DISK_MONITOR_INTERVAL_SECS: u64 = 60;
pub const DEFAULT_INBOX_ACKED_RETENTION_SECS: u64 = 604_800;
pub const DEFAULT_INBOX_PRUNE_INTERVAL_SECS: u64 = 3_600;
pub const DEFAULT_DAEMON_DISK_WARN_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const DEFAULT_DAEMON_DISK_WARN_FREE_PERCENT: u8 = 0;

/// Where an effective daemon disk warning threshold came from. Resolution
/// picks, per component independently, the first configured value in the
/// order new key, legacy key, built-in default.
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum DaemonDiskThresholdSource {
    NewKey,
    LegacyKey,
    #[default]
    Default,
}

/// Effective daemon disk monitor configuration after threshold resolution.
///
/// Compatibility: the legacy `runtime.command_task_min_free_disk_bytes` /
/// `runtime.command_task_min_free_disk_percent` keys are only read here; they
/// no longer affect command output limits.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct DaemonDiskMonitorConfig {
    pub enabled: bool,
    pub interval_secs: u64,
    pub warn_free_bytes: u64,
    pub warn_free_percent: u8,
    pub warn_free_bytes_source: DaemonDiskThresholdSource,
    pub warn_free_percent_source: DaemonDiskThresholdSource,
}

impl Default for DaemonDiskMonitorConfig {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_DAEMON_DISK_MONITOR_ENABLED,
            interval_secs: DEFAULT_DAEMON_DISK_MONITOR_INTERVAL_SECS,
            warn_free_bytes: DEFAULT_DAEMON_DISK_WARN_FREE_BYTES,
            warn_free_percent: DEFAULT_DAEMON_DISK_WARN_FREE_PERCENT,
            warn_free_bytes_source: DaemonDiskThresholdSource::Default,
            warn_free_percent_source: DaemonDiskThresholdSource::Default,
        }
    }
}

/// Resolve one threshold component: explicit new key, then explicitly
/// configured legacy key, then the new default. An explicit zero disables
/// the component and wins over a legacy value.
fn resolve_daemon_disk_threshold<T: Copy>(
    new_value: Option<T>,
    legacy_value: Option<T>,
    default_value: T,
) -> (T, DaemonDiskThresholdSource) {
    match (new_value, legacy_value) {
        (Some(value), _) => (value, DaemonDiskThresholdSource::NewKey),
        (None, Some(value)) => (value, DaemonDiskThresholdSource::LegacyKey),
        (None, None) => (default_value, DaemonDiskThresholdSource::Default),
    }
}

#[doc(hidden)]
pub fn resolve_daemon_disk_monitor_config(
    stored_config: &HolonConfigFile,
) -> DaemonDiskMonitorConfig {
    let runtime = &stored_config.runtime;
    let (warn_free_bytes, warn_free_bytes_source) = resolve_daemon_disk_threshold(
        runtime.daemon_disk_warn_free_bytes,
        runtime.command_task_min_free_disk_bytes,
        DEFAULT_DAEMON_DISK_WARN_FREE_BYTES,
    );
    let (warn_free_percent, warn_free_percent_source) = resolve_daemon_disk_threshold(
        runtime
            .daemon_disk_warn_free_percent
            .map(|value| value.min(100)),
        runtime
            .command_task_min_free_disk_percent
            .map(|value| value.min(100)),
        DEFAULT_DAEMON_DISK_WARN_FREE_PERCENT,
    );
    DaemonDiskMonitorConfig {
        enabled: runtime
            .daemon_disk_monitor_enabled
            .unwrap_or(DEFAULT_DAEMON_DISK_MONITOR_ENABLED),
        interval_secs: runtime
            .daemon_disk_monitor_interval_secs
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_DAEMON_DISK_MONITOR_INTERVAL_SECS),
        warn_free_bytes,
        warn_free_percent,
        warn_free_bytes_source,
        warn_free_percent_source,
    }
}

#[doc(hidden)]
pub fn resolve_runtime_db_retention_policy(
    stored_config: &HolonConfigFile,
) -> Result<holon_storage::retention_config::RuntimeDbRetentionPolicy> {
    let configured = &stored_config.runtime.retention;
    let defaults = holon_storage::retention_config::RuntimeDbRetentionPolicy::default();
    holon_storage::retention_config::RuntimeDbRetentionPolicy {
        enabled: configured.enabled.unwrap_or(defaults.enabled),
        audit_events_days: configured
            .audit_events_days
            .unwrap_or(defaults.audit_events_days),
        transcript_entries_days: configured
            .transcript_entries_days
            .unwrap_or(defaults.transcript_entries_days),
        tool_executions_days: configured
            .tool_executions_days
            .unwrap_or(defaults.tool_executions_days),
        audit_events_min_rows_per_scope: configured
            .audit_events_min_rows_per_scope
            .unwrap_or(defaults.audit_events_min_rows_per_scope),
        transcript_entries_min_rows: configured
            .transcript_entries_min_rows
            .unwrap_or(defaults.transcript_entries_min_rows),
        tool_executions_min_rows: configured
            .tool_executions_min_rows
            .unwrap_or(defaults.tool_executions_min_rows),
        usage_attempts_days: configured
            .usage_attempts_days
            .unwrap_or(defaults.usage_attempts_days),
        usage_attempts_min_rows: configured
            .usage_attempts_min_rows
            .unwrap_or(defaults.usage_attempts_min_rows),
        interval_hours: configured.interval_hours.unwrap_or(defaults.interval_hours),
        incremental_vacuum_pages: configured
            .incremental_vacuum_pages
            .unwrap_or(defaults.incremental_vacuum_pages),
    }
    .validate()
}

#[doc(hidden)]
pub fn resolve_disable_provider_fallback_override(
    env_override: Option<&str>,
    stored_config: &HolonConfigFile,
) -> Result<bool> {
    match env_override {
        Some(value) => parse_bool_value(value)
            .map_err(|_| anyhow!("HOLON_DISABLE_PROVIDER_FALLBACK expects a boolean"))?
            .ok_or_else(|| anyhow!("HOLON_DISABLE_PROVIDER_FALLBACK expects a boolean")),
        None => Ok(stored_config
            .runtime
            .disable_provider_fallback
            .unwrap_or(false)),
    }
}

#[cfg(test)]
mod provider_timeouts_tests;

#[cfg(test)]
mod tests;
