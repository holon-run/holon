use std::path::PathBuf;

use chrono::{DateTime, Utc};
use holon_config::web_config::WebProviderCapabilityMetadata;
pub use holon_config::DaemonDiskThresholdSource;
use holon_domain::RuntimeFailureSummary;
use holon_storage::RuntimeDbProtectionStatus;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// The application resolves the configuration; the wire crate owns its projected shape.
pub trait RuntimeConfigSource {
    fn config_surface(&self) -> RuntimeConfigSurface;
    fn decision_surface(&self) -> RuntimeDecisionSurface;
}

impl<T: RuntimeConfigSource> RuntimeConfigSource for std::sync::Arc<T> {
    fn config_surface(&self) -> RuntimeConfigSurface {
        self.as_ref().config_surface()
    }

    fn decision_surface(&self) -> RuntimeDecisionSurface {
        self.as_ref().decision_surface()
    }
}

impl RuntimeConfigSurface {
    pub fn new(config: &impl RuntimeConfigSource) -> Self {
        config.config_surface()
    }
}

impl RuntimeDecisionSurface {
    pub fn from_app_config(config: &impl RuntimeConfigSource) -> Self {
        config.decision_surface()
    }
}

/// Fixed startup phase names for the listen-first startup window (#4713).
/// Reported by `/health`, the control runtime status/readiness surfaces, and
/// `daemon status` while startup recovery is in flight. Integration tests
/// assert these names, so they are contract.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStartupPhase {
    /// Storage preparation and listener binding still precede recovery.
    Starting,
    /// Durable reconcile and obligated-agent recovery are running.
    Reconciling,
    /// The default agent is being activated before readiness is declared.
    PreparingDefaultAgent,
    /// Startup finished; `healthy` is authoritative.
    Ready,
}

/// Evidence available when startup cannot safely complete a durable queue
/// recovery write: a startup queue compare-and-set was rejected by a
/// constraint and its transaction was confirmed rolled back. External
/// structural damage to the queue schema fails startup before listening and
/// is never reported through this value.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStartupQueueFailure {
    QueueRecoveryWriteFailedUnknownScope,
}

/// Progress counters for obligated-agent recovery during startup.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeStartupProgressCounts {
    #[serde(default)]
    pub candidates: u64,
    #[serde(default)]
    pub completed: u64,
    #[serde(default)]
    pub skipped: u64,
    #[serde(default)]
    pub quarantined: u64,
    #[serde(default)]
    pub failed: u64,
    /// Candidates not yet resolved into one of the terminal counters above.
    #[serde(default)]
    pub pending: u64,
}

/// Structured `Starting` information for the listen-first startup window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeStartupProgress {
    pub phase: RuntimeStartupPhase,
    pub phase_elapsed_ms: u64,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub progress: RuntimeStartupProgressCounts,
}

/// Response of the unauthenticated `/health` endpoint (#4713): liveness plus
/// the structured startup phase while the listen-first startup window is
/// open, and `ready`/healthy once startup finished.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeHealthResponse {
    pub ok: bool,
    pub healthy: bool,
    pub startup: RuntimeStartupProgress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_monitor: Option<DaemonDiskMonitorStatus>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DaemonDiskStorageRole {
    RuntimeState,
    CommandOutput,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonDiskPressure {
    Unknown,
    Healthy,
    Low,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonDiskSampleResult {
    Ok,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonDiskFilesystemStatus {
    pub roles: Vec<DaemonDiskStorageRole>,
    pub sampled_at: DateTime<Utc>,
    pub result: DaemonDiskSampleResult,
    /// Measurements and pressure are from the last successful sample;
    /// when result is `failed` they are stale, not a new measurement.
    pub available_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub threshold_bytes: Option<u64>,
    pub pressure: DaemonDiskPressure,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonDiskMonitorStatus {
    pub enabled: bool,
    pub interval_secs: u64,
    pub warn_free_bytes: u64,
    pub warn_free_bytes_source: DaemonDiskThresholdSource,
    pub warn_free_percent: u8,
    pub warn_free_percent_source: DaemonDiskThresholdSource,
    pub filesystems: Vec<DaemonDiskFilesystemStatus>,
}

/// Sanitized daemon-wide diagnostics for exclusive single-consumer event sources.
/// Never carries credentials, raw upstream error messages, subscription arguments,
/// raw cursors, or raw event payloads.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExclusiveEventSourcesStatus {
    #[serde(default)]
    pub hosts: Vec<ExclusiveHostStatus>,
    #[serde(default)]
    pub streams: Vec<ExclusiveStreamStatus>,
    #[serde(default)]
    pub bindings: Vec<ExclusiveBindingStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_binding_errors: Vec<ExclusiveBindingErrorRecord>,
}

impl ExclusiveEventSourcesStatus {
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
            && self.streams.is_empty()
            && self.bindings.is_empty()
            && self.recent_binding_errors.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExclusiveHostStatus {
    pub exclusive_host_key: String,
    pub trusted_provider_id: String,
    pub state: String,
    pub fence_failed: bool,
    pub active_stream_count: usize,
    pub active_subscriber_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExclusiveStreamStatus {
    pub stream_key: String,
    pub exclusive_host_key: String,
    pub trusted_provider_id: String,
    pub recovery_mode: String,
    pub active: bool,
    pub stream_generation: u64,
    pub active_subscribers: usize,
    pub collected_events: u64,
    pub deduped_events: u64,
    pub conflict_quarantined_events: u64,
    pub matched_deliveries: u64,
    pub delivered_entries: u64,
    pub committed_batches: u64,
    pub commit_failures: u64,
    pub conflict_count: u64,
    pub backpressure_pauses: u64,
    pub discarded_late_batches: u64,
    pub fenced_batches: u64,
    pub pending_delivery_count: u64,
    pub max_pending_deliveries_per_stream: u64,
    pub pending_payload_bytes: u64,
    pub max_pending_payload_bytes_per_stream: u64,
    pub source_dedup_count: u64,
    pub max_source_dedup_entries_per_stream: u64,
    pub has_committed_cursor: bool,
    pub last_committed_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_committed_at: Option<DateTime<Utc>>,
    pub gap_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gap_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gap_replayable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gap_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gap_observed_at: Option<DateTime<Utc>>,
    pub backoff_active: bool,
    pub halted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExclusiveBindingStatus {
    pub binding_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_key: Option<String>,
    pub binding_generation: u64,
    pub status: String,
    pub failure_scope: String,
    pub pending_delivery_count: u64,
    pub delivered_entries: u64,
    pub delivery_attempts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<DateTime<Utc>>,
    pub gap_detected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExclusiveBindingErrorRecord {
    pub binding_id: String,
    pub error_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeStatusResponse {
    pub ok: bool,
    pub healthy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelStatus>,
    pub pid: u32,
    pub home_dir: PathBuf,
    pub socket_path: PathBuf,
    pub http_addr: String,
    pub started_at: DateTime<Utc>,
    pub config_fingerprint: String,
    #[serde(default)]
    pub product_version: String,
    #[serde(default)]
    pub control_protocol_version: u32,
    #[serde(default)]
    pub lifecycle_owner: DaemonLifecycleOwner,
    #[serde(default)]
    pub executable_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<RuntimeActivitySummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_surface: Option<RuntimeStartupSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_surface: Option<RuntimeConfigSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_from_previous_run: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<RuntimeFailureSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_db_protection: Option<RuntimeDbProtectionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_queue_failure: Option<RuntimeStartupQueueFailure>,
    /// Structured startup phase and recovery progress while the daemon is
    /// still starting. Absent on surfaces without a startup tracker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup: Option<RuntimeStartupProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_monitor: Option<DaemonDiskMonitorStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_event_sources: Option<ExclusiveEventSourcesStatus>,
    /// Explicit server capability proof for non-exclusive multi-writer
    /// workspace semantics (#5844). Absent on older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_capabilities: Option<holon_domain::WorkspaceCapabilities>,
}

impl RuntimeStatusResponse {
    /// Classify the server's workspace write-exclusivity semantics from
    /// explicit capability proof. Missing capability metadata never implies
    /// non-exclusive multi-writer support.
    pub fn workspace_server_semantics(&self) -> holon_domain::WorkspaceServerSemantics {
        match self.workspace_capabilities {
            Some(caps) if caps.non_exclusive_write => {
                holon_domain::WorkspaceServerSemantics::NonExclusiveMultiWriter
            }
            Some(_) => holon_domain::WorkspaceServerSemantics::LegacyExclusive,
            None => holon_domain::WorkspaceServerSemantics::Unknown,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeStartupSurface {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_home_dir: Option<PathBuf>,
    pub home_dir: PathBuf,
    pub socket_path: PathBuf,
    pub workspace_dir: PathBuf,
    pub default_agent_id: String,
    #[serde(default)]
    pub callback_base_url: String,
    pub control_token_configured: bool,
    pub control_auth_mode: RuntimeControlAuthMode,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeControlAuthMode {
    Auto,
    Required,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeConfigSurface {
    /// Supported profile IDs, not a check of local installation or authentication.
    #[serde(default)]
    pub available_acp_harness_profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_acp_harness_profile: Option<String>,
    pub model_default: String,
    pub model_fallbacks: Vec<String>,
    pub vision_default: Option<String>,
    pub image_generation_default: Option<String>,
    #[serde(default)]
    pub decision: RuntimeDecisionSurface,
    pub model_catalog: Vec<String>,
    pub unknown_model_fallback_configured: bool,
    pub runtime_max_output_tokens: u32,
    pub default_tool_output_tokens: u32,
    pub max_tool_output_tokens: u32,
    pub command_task_output_retention_bytes: u64,
    pub command_task_output_quota_bytes: u64,
    pub command_task_min_free_disk_bytes: u64,
    pub command_task_min_free_disk_percent: u8,
    pub disable_provider_fallback: bool,
    pub runtime_db_retention: holon_storage::retention_config::RuntimeDbRetentionPolicy,
    pub providers: Vec<RuntimeProviderSummary>,
    pub web_search: RuntimeWebSearchSummary,
    #[serde(default)]
    pub available_search_provider_kinds: Vec<RuntimeWebSearchProviderKindSummary>,
    pub web_search_providers: Vec<RuntimeWebSearchProviderSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeDecisionSurface {
    pub enabled: bool,
    pub model: Option<String>,
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default)]
    pub decision_capable: bool,
    #[serde(default)]
    pub credential_configured: bool,
    #[serde(default)]
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub local_onnx: RuntimeDecisionLocalOnnxSurface,
    #[serde(default)]
    pub tools: RuntimeDecisionToolsSurface,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeDecisionLocalOnnxSurface {
    pub enabled: bool,
    pub preset: Option<String>,
    pub model_dir: Option<String>,
    pub variant: Option<String>,
    pub num_threads: Option<usize>,
    pub checksum: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeDecisionToolsSurface {
    pub enabled: bool,
    pub max_calls_per_turn: Option<usize>,
    pub timeout_ms: u64,
    pub min_confidence_percent: u8,
}

impl Default for RuntimeDecisionToolsSurface {
    fn default() -> Self {
        Self {
            enabled: false,
            max_calls_per_turn: None,
            timeout_ms: 1500,
            min_confidence_percent: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeProviderSummary {
    pub id: String,
    /// Endpoint this entry routes to; `default` is the provider entry point.
    #[serde(default)]
    pub endpoint: String,
    /// Route provider this entry belongs to.
    #[serde(default)]
    pub route_provider: String,
    /// `primary` for first-class providers, `advanced` for explicitly
    /// configured internal protocol sub-endpoints.
    #[serde(default)]
    pub exposure: String,
    pub transport: String,
    pub base_url: String,
    pub oauth_supported: bool,
    pub api_key_supported: bool,
    pub credential_source: String,
    pub credential_kind: String,
    pub credential_env: Option<String>,
    pub credential_profile: Option<String>,
    pub credential_external: Option<String>,
    pub credential_configured: bool,
    pub configured_in_config: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<RuntimeProviderDiscoverySummary>,
}

/// Effective model-discovery settings for a provider as resolved at runtime.
/// `None` on [`RuntimeProviderSummary`] means nothing is configured and the
/// built-in/transport default still applies.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeProviderDiscoverySummary {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Resolved decoder name (`openai_compatible`, `magpie`, ...). Kept as a
    /// string so the wire surface stays stable if more decoders are added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeWebSearchSummary {
    pub enabled: bool,
    pub builtin_provider_enabled: bool,
    pub provider: String,
    pub mode: String,
    pub providers: Vec<String>,
    pub max_results: usize,
    pub max_provider_attempts: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeWebSearchProviderSummary {
    pub id: String,
    pub kind: String,
    pub base_url: Option<String>,
    pub engine_id: Option<String>,
    pub credential_profile: Option<String>,
    pub credential_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RuntimeWebSearchProviderKindSummary {
    pub kind: String,
    pub capabilities: WebProviderCapabilityMetadata,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeActivityState {
    Idle,
    Waiting,
    Processing,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeActivitySummary {
    pub state: RuntimeActivityState,
    pub active_agent_count: usize,
    pub active_task_count: usize,
    pub processing_agent_count: usize,
    pub waiting_agent_count: usize,
    /// Agents currently quarantined in this boot's live in-memory
    /// generation. Distinct from the persisted quarantine-boot report.
    #[serde(default)]
    pub quarantined_agent_count: usize,
    /// The quarantined agents behind `quarantined_agent_count`, from the
    /// same single snapshot read: sorted by agent_id and bounded by the
    /// persisted report's entry cap (#4976). Never an admission input.
    #[serde(default)]
    pub quarantined_agents: Vec<RuntimeActivityQuarantinedAgent>,
    /// Quarantined agents omitted from `quarantined_agents` by the list
    /// cap; zero unless truncation occurred (#4976).
    #[serde(default)]
    pub quarantined_agents_omitted: usize,
    /// Deletion jobs currently parked in `needs_attention`.
    #[serde(default)]
    pub needs_attention_deletion_count: usize,
}

/// One live quarantined agent in this boot's in-memory generation, as
/// reported by the authenticated control status. Diagnostic metadata only;
/// never an admission input (#4976).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeActivityQuarantinedAgent {
    pub agent_id: String,
    pub stage: RuntimeActivityQuarantineStage,
    pub reason: RuntimeActivityQuarantineReason,
    /// Fixed non-sensitive detail; absent when the reason has no finer
    /// code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_code: Option<RuntimeActivityQuarantineDetailCode>,
}

/// Wire mirror of the runtime quarantine stage (#4976).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeActivityQuarantineStage {
    StorageConstructor,
    StartupRecovery,
}

/// Wire mirror of the runtime quarantine reason (#4976).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeActivityQuarantineReason {
    ProjectionChanged,
    DispatchMemoryMissingStart,
    CurrentProviderRecoveryEvidenceUnproven,
    StartupRecoveryTimeout,
    BootstrapStateInconsistent,
    CommittedPublicationRequiresPreparation,
}

/// Wire mirror of the runtime quarantine detail code (#4976).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeActivityQuarantineDetailCode {
    InputEvidenceReferenceMissing,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeShutdownResponse {
    pub ok: bool,
    pub pid: u32,
    pub home_dir: PathBuf,
    pub shutdown_requested: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonLifecycleOwner {
    #[default]
    Standalone,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TunnelPhase {
    Starting,
    Connected,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelStatus {
    pub phase: TunnelPhase,
    pub public_url: String,
    pub message: String,
}

impl From<holon_config::ControlAuthMode> for RuntimeControlAuthMode {
    fn from(value: holon_config::ControlAuthMode) -> Self {
        use holon_config::ControlAuthMode;
        match value {
            ControlAuthMode::Auto => Self::Auto,
            ControlAuthMode::Required => Self::Required,
            ControlAuthMode::Disabled => Self::Disabled,
        }
    }
}
