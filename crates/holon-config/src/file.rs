use super::*;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HolonConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_serve_desired_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "AuthConfigFile::is_empty")]
    pub auth: AuthConfigFile,
    #[serde(default, skip_serializing_if = "ApiConfigFile::is_empty")]
    pub api: ApiConfigFile,
    #[serde(default, skip_serializing_if = "LocalAppsConfigFile::is_empty")]
    pub local_apps: LocalAppsConfigFile,
    #[serde(default, skip_serializing_if = "ModelConfigFile::is_empty")]
    pub model: ModelConfigFile,
    #[serde(default, skip_serializing_if = "ModelsConfigFile::is_empty")]
    pub models: ModelsConfigFile,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: ProvidersConfigFile,
    #[serde(default, skip_serializing_if = "RuntimeConfigFile::is_empty")]
    pub runtime: RuntimeConfigFile,
    #[serde(default, skip_serializing_if = "DecisionConfigFile::is_empty")]
    pub decision: DecisionConfigFile,
    #[serde(default, skip_serializing_if = "VisionConfigFile::is_empty")]
    pub vision: VisionConfigFile,
    #[serde(default, skip_serializing_if = "ImageGenerationConfigFile::is_empty")]
    pub image_generation: ImageGenerationConfigFile,
    #[serde(default, skip_serializing_if = "TuiConfigFile::is_empty")]
    pub tui: TuiConfigFile,
    #[serde(default, skip_serializing_if = "WebConfigFile::is_empty")]
    pub web: WebConfigFile,
    #[serde(default, skip_serializing_if = "XSearchConfigFile::is_empty")]
    pub x_search: XSearchConfigFile,
    #[serde(default, skip_serializing_if = "AgentTemplatesConfigFile::is_empty")]
    pub agent_templates: AgentTemplatesConfigFile,
    #[serde(
        default,
        alias = "mcp",
        skip_serializing_if = "ConnectorConfigFile::is_empty"
    )]
    pub connectors: ConnectorConfigFile,
}

pub const DEFAULT_LOCAL_APP_MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct LocalAppsConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_asset_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csp: Option<String>,
}

impl LocalAppsConfigFile {
    pub fn is_empty(&self) -> bool {
        self.max_asset_bytes.is_none() && self.csp.is_none()
    }

    pub fn max_asset_bytes(&self) -> u64 {
        self.max_asset_bytes
            .unwrap_or(DEFAULT_LOCAL_APP_MAX_ASSET_BYTES)
    }

    pub fn csp_header_value(&self) -> Result<Option<HeaderValue>> {
        self.csp
            .as_ref()
            .map(|policy| {
                policy
                    .parse::<HeaderValue>()
                    .context("local_apps.csp must be a valid HTTP header value")
            })
            .transpose()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DecisionConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Shared provider model route used by Decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_onnx: Option<DecisionLocalOnnxConfigFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_capacity: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<DecisionToolsConfigFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DecisionToolsConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_calls_per_turn: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DecisionLocalOnnxConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Named model preset. The preset is resolved into the managed cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_threads: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AuthConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<AuthenticationMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc: Option<OidcConfigFile>,
    #[serde(default, skip_serializing_if = "SessionConfigFile::is_empty")]
    pub session: SessionConfigFile,
}

impl AuthConfigFile {
    pub fn is_empty(&self) -> bool {
        self.mode.is_none() && self.oidc.is_none() && self.session.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OidcConfigFile {
    pub issuer_url: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SessionConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absolute_ttl_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_ttl_seconds: Option<u64>,
}

impl SessionConfigFile {
    pub fn is_empty(&self) -> bool {
        self.absolute_ttl_seconds.is_none() && self.idle_ttl_seconds.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct XSearchConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
}

impl XSearchConfigFile {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.model.is_none() && self.timeout_seconds.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ApiConfigFile {
    #[serde(default, skip_serializing_if = "ApiPromptConfigFile::is_empty")]
    pub prompt: ApiPromptConfigFile,
    #[serde(default, skip_serializing_if = "ApiCorsConfigFile::is_empty")]
    pub cors: ApiCorsConfigFile,
    #[serde(default, skip_serializing_if = "ApiCsrfConfigFile::is_empty")]
    pub csrf: ApiCsrfConfigFile,
    #[serde(default, skip_serializing_if = "ApiProjectionConfigFile::is_empty")]
    pub projection: ApiProjectionConfigFile,
}

impl ApiConfigFile {
    pub fn is_empty(&self) -> bool {
        self.prompt.is_empty()
            && self.cors.is_empty()
            && self.csrf.is_empty()
            && self.projection.is_empty()
    }
}

pub const DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ApiPromptConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_max_bytes: Option<u64>,
}

impl ApiPromptConfigFile {
    pub fn is_empty(&self) -> bool {
        self.attachment_max_bytes.is_none()
    }

    pub fn attachment_max_bytes(&self) -> u64 {
        self.attachment_max_bytes
            .unwrap_or(DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES)
    }

    pub fn body_max_bytes(&self) -> usize {
        // Keep the original text budget and allow room for Base64 and JSON.
        (self.attachment_max_bytes() as usize)
            .saturating_mul(2)
            .max(32 * 1024 * 1024)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ApiCsrfConfigFile {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_origins: Vec<String>,
}

impl ApiCsrfConfigFile {
    pub fn is_empty(&self) -> bool {
        self.trusted_origins.is_empty()
    }
}

pub const DEFAULT_API_PROJECTION_MAX_LEADERS: u64 = 16;
pub const DEFAULT_API_PROJECTION_CACHE_TTL_MS: u64 = 500;

/// HTTP API projection gate capacity. Projection builds are read-only;
/// these knobs bound concurrent distinct builds and how long a finished
/// build is reused.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ApiProjectionConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_leaders: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl_ms: Option<u64>,
}

impl ApiProjectionConfigFile {
    pub fn is_empty(&self) -> bool {
        self.max_leaders.is_none() && self.cache_ttl_ms.is_none()
    }

    pub fn max_leaders(&self) -> usize {
        self.max_leaders
            .unwrap_or(DEFAULT_API_PROJECTION_MAX_LEADERS) as usize
    }

    pub fn cache_ttl_ms(&self) -> u64 {
        self.cache_ttl_ms
            .unwrap_or(DEFAULT_API_PROJECTION_CACHE_TTL_MS)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiCorsConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_origins: Vec<String>,
    #[serde(
        default = "default_api_cors_allowed_methods",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub allowed_methods: Vec<String>,
    #[serde(
        default = "default_api_cors_allowed_headers",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub allowed_headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_credentials: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_seconds: Option<u64>,
}

impl Default for ApiCorsConfigFile {
    fn default() -> Self {
        Self {
            enabled: None,
            allowed_origins: vec![],
            allowed_methods: default_api_cors_allowed_methods(),
            allowed_headers: default_api_cors_allowed_headers(),
            allow_credentials: None,
            max_age_seconds: Some(600),
        }
    }
}

impl ApiCorsConfigFile {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.allowed_origins.is_empty()
            && self.allowed_methods == default_api_cors_allowed_methods()
            && self.allowed_headers == default_api_cors_allowed_headers()
            && self.allow_credentials.is_none()
            && self.max_age_seconds == Some(600)
    }

    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    pub fn allow_credentials(&self) -> bool {
        self.allow_credentials.unwrap_or(false)
    }

    pub fn max_age_seconds(&self) -> u64 {
        self.max_age_seconds.unwrap_or(600)
    }
}

#[doc(hidden)]
pub fn default_api_cors_allowed_methods() -> Vec<String> {
    ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

#[doc(hidden)]
pub fn default_api_cors_allowed_headers() -> Vec<String> {
    [
        "content-type",
        "authorization",
        "x-holon-expected-incarnation",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelConfigFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub route_options: BTreeMap<String, ModelRouteOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallbacks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_fallback: Option<ModelRuntimeOverride>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelsConfigFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub catalog: BTreeMap<String, ModelRuntimeOverride>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, ModelRouteRuntimeOverride>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VisionConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ImageGenerationConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

pub type ProvidersConfigFile = BTreeMap<ProviderId, ProviderConfigFile>;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderConfigFile {
    pub transport: ProviderTransportKind,
    pub base_url: String,
    pub auth: ProviderAuthConfig,
    #[serde(default, skip_serializing_if = "ProviderHeaders::is_empty")]
    pub headers: ProviderHeaders,
    #[serde(default, skip_serializing_if = "ProviderTimeoutsConfig::is_empty")]
    pub timeouts: ProviderTimeoutsConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_web_search: Option<ProviderBuiltinWebSearchConfig>,
    /// Overrides the endpoint's prompt-cache capabilities (defaults come
    /// from the built-in provider registry; custom providers default to
    /// `cache_control = true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_capabilities: Option<AnthropicCacheCapabilities>,
    /// Provider-level model discovery default for every endpoint of this
    /// provider. Endpoint entries override it; an explicit `disabled` kind
    /// opts out of the transport default fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<ProviderDiscoveryConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub endpoints: BTreeMap<ProviderEndpointId, ProviderEndpointConfigFile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plans: BTreeMap<String, ProviderPlanConfigFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderEndpointConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<ProviderTransportKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ProviderAuthConfig>,
    #[serde(default, skip_serializing_if = "ProviderHeaders::is_empty")]
    pub headers: ProviderHeaders,
    #[serde(default, skip_serializing_if = "ProviderTimeoutsConfig::is_empty")]
    pub timeouts: ProviderTimeoutsConfig,
    /// Endpoint-level discovery override. Wins over the provider-level default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<ProviderDiscoveryConfig>,
}

impl ProviderEndpointConfigFile {
    /// True when every field is unset: an empty leftover entry that should be
    /// dropped on load rather than surfaced as a configured endpoint.
    pub fn is_empty(&self) -> bool {
        self.transport.is_none()
            && self.base_url.is_none()
            && self
                .auth
                .as_ref()
                .is_none_or(ProviderAuthConfig::is_effectively_empty)
            && self.headers.is_empty()
            && self.timeouts.is_empty()
            && self.discovery.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderPlanConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<ProviderEndpointId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentTemplatesConfigFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub remote_sources: BTreeMap<String, AgentTemplateRemoteSourceConfigFile>,
}

impl AgentTemplatesConfigFile {
    pub fn is_empty(&self) -> bool {
        self.remote_sources.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentTemplateRemoteSourceConfigFile {
    pub url: String,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_profile: Option<String>,
}

impl AgentTemplateRemoteSourceConfigFile {
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeConfigFile {
    /// Load-time environment policy; never read from or written to config.json.
    #[serde(skip)]
    pub context_budget_overrides: ContextBudgetOverrides,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "holon_domain::timezone::deserialize_optional_timezone"
    )]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tool_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_output_tokens: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_inbox_max_payload_bytes"
    )]
    pub inbox_max_payload_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_task_output_retention_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_task_output_quota_bytes: Option<u64>,
    /// Legacy pre-monitor free-space waterline. Accepted only as a
    /// compatibility input for `runtime.daemon_disk_warn_free_bytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_task_min_free_disk_bytes: Option<u64>,
    /// Legacy pre-monitor free-space percentage. Accepted only as a
    /// compatibility input for `runtime.daemon_disk_warn_free_percent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_task_min_free_disk_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_disk_monitor_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_disk_monitor_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_disk_warn_free_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_disk_warn_free_percent: Option<u8>,
    #[serde(
        default,
        deserialize_with = "deserialize_inbox_seconds",
        skip_serializing_if = "Option::is_none"
    )]
    pub inbox_acked_retention_secs: Option<u64>,
    #[serde(
        default,
        deserialize_with = "deserialize_inbox_seconds",
        skip_serializing_if = "Option::is_none"
    )]
    pub inbox_prune_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_provider_fallback: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduler: Option<String>,
    #[serde(default, skip_serializing_if = "RuntimeDbReadersConfigFile::is_empty")]
    pub db_readers: RuntimeDbReadersConfigFile,
    #[serde(default, skip_serializing_if = "RuntimeRetentionConfigFile::is_empty")]
    pub retention: RuntimeRetentionConfigFile,
    #[serde(
        default,
        skip_serializing_if = "RuntimeStateMemoryConfigFile::is_empty"
    )]
    pub state_memory: RuntimeStateMemoryConfigFile,
    #[serde(
        default,
        skip_serializing_if = "RuntimeReclamationConfigFile::is_empty"
    )]
    pub reclamation: RuntimeReclamationConfigFile,
    #[serde(
        default,
        skip_serializing_if = "RuntimeDiagnosticsConfigFile::is_empty"
    )]
    pub diagnostics: RuntimeDiagnosticsConfigFile,
    #[serde(
        default,
        skip_serializing_if = "RuntimeObservabilityConfigFile::is_empty"
    )]
    pub observability: RuntimeObservabilityConfigFile,
    #[serde(default, skip_serializing_if = "AcpConfigFile::is_empty")]
    pub acp: AcpConfigFile,
}

/// Host-lifetime limits. Historical bytes are separate from current facts,
/// pending input bodies, candidate allocations and in-flight pins.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeStateMemoryConfigFile {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_state_memory_limit"
    )]
    pub history_per_agent_bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_state_memory_limit"
    )]
    pub history_host_bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_state_memory_limit"
    )]
    pub pending_per_agent_count: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_state_memory_limit"
    )]
    pub pending_per_agent_bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_state_memory_limit"
    )]
    pub pending_host_bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_state_memory_limit"
    )]
    pub record_limit: Option<u64>,
}

/// Legacy sizing hints retained for configuration/report compatibility.
/// Cumulative state sizes are observational and do not reject runtime work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StateMemoryLimits {
    pub history_per_agent_bytes: u64,
    pub history_host_bytes: u64,
    pub pending_per_agent_count: u64,
    pub pending_per_agent_bytes: u64,
    pub pending_host_bytes: u64,
    pub record_limit: u64,
}
impl Default for StateMemoryLimits {
    fn default() -> Self {
        Self {
            history_per_agent_bytes: 33554432,
            history_host_bytes: 536870912,
            pending_per_agent_count: 1024,
            pending_per_agent_bytes: 33554432,
            pending_host_bytes: 268435456,
            record_limit: 65536,
        }
    }
}
impl RuntimeStateMemoryConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.history_per_agent_bytes.is_none()
            && self.history_host_bytes.is_none()
            && self.pending_per_agent_count.is_none()
            && self.pending_per_agent_bytes.is_none()
            && self.pending_host_bytes.is_none()
            && self.record_limit.is_none()
    }
    pub fn resolve(&self) -> Result<StateMemoryLimits> {
        let defaults = StateMemoryLimits::default();
        let limits = StateMemoryLimits {
            history_per_agent_bytes: self
                .history_per_agent_bytes
                .unwrap_or(defaults.history_per_agent_bytes),
            history_host_bytes: self
                .history_host_bytes
                .unwrap_or(defaults.history_host_bytes),
            pending_per_agent_count: self
                .pending_per_agent_count
                .unwrap_or(defaults.pending_per_agent_count),
            pending_per_agent_bytes: self
                .pending_per_agent_bytes
                .unwrap_or(defaults.pending_per_agent_bytes),
            pending_host_bytes: self
                .pending_host_bytes
                .unwrap_or(defaults.pending_host_bytes),
            record_limit: self.record_limit.unwrap_or(defaults.record_limit),
        };
        limits.validate()?;
        Ok(limits)
    }
}
impl StateMemoryLimits {
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("history_per_agent_bytes", self.history_per_agent_bytes),
            ("history_host_bytes", self.history_host_bytes),
            ("pending_per_agent_count", self.pending_per_agent_count),
            ("pending_per_agent_bytes", self.pending_per_agent_bytes),
            ("pending_host_bytes", self.pending_host_bytes),
            ("record_limit", self.record_limit),
        ] {
            if value == 0 {
                return Err(anyhow!("runtime.state_memory.{name} must be positive"));
            }
        }
        Ok(())
    }
}
fn deserialize_optional_state_memory_limit<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<u64>::deserialize(deserializer)?;
    if value == Some(0) {
        return Err(D::Error::custom("state memory limits must be positive"));
    }
    Ok(value)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeDiagnosticsConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_capacity: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_trace_threshold_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate_permyriad: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_age_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_max_traces: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_min_traces: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_delete_batch: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeObservabilityConfigFile {
    #[serde(default, skip_serializing_if = "OtlpExporterConfigFile::is_empty")]
    pub otlp: OtlpExporterConfigFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OtlpExporterConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_capacity: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// ACP harness configuration for agents whose execution driver is `acp`.
///
/// The profile overrides are declarative: they never carry credentials, and
/// the harness process still receives only allowlisted environment variables.
pub const DEFAULT_ACP_IDLE_RETIREMENT_MS: u64 = 60_000;
pub const MAX_ACP_IDLE_RETIREMENT_MS: u64 = 24 * 60 * 60 * 1_000;

fn deserialize_optional_acp_idle_retirement_ms<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<u64>::deserialize(deserializer)?;
    if let Some(ms) = value {
        if ms == 0 || ms > MAX_ACP_IDLE_RETIREMENT_MS {
            return Err(D::Error::custom(format!(
                "runtime.acp.idle_retirement_ms must be between 1 and {MAX_ACP_IDLE_RETIREMENT_MS}"
            )));
        }
    }
    Ok(value)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AcpConfigFile {
    /// Harness profile used when an ACP-driven agent does not name one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_harness_profile: Option<String>,
    /// How long an interactive approval or elicitation may wait for an operator
    /// answer before the driver applies its unattended fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_timeout_ms: Option<u64>,
    /// How long an idle resident ACP harness process is kept alive before retirement
    /// (`1..=MAX_ACP_IDLE_RETIREMENT_MS`, defaults to 60s).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_acp_idle_retirement_ms"
    )]
    pub idle_retirement_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, AcpHarnessProfileConfigFile>,
}

impl AcpConfigFile {
    pub fn is_empty(&self) -> bool {
        self.default_harness_profile.is_none()
            && self.interaction_timeout_ms.is_none()
            && self.idle_retirement_ms.is_none()
            && self.profiles.is_empty()
    }

    pub fn profile(&self, name: &str) -> Option<&AcpHarnessProfileConfigFile> {
        self.profiles.get(name)
    }

    /// Whether the harness launch suppresses upstream telemetry.
    ///
    /// Defaults to `true`; profiles that declare no telemetry flag ignore it.
    /// Set `runtime.acp.profiles.<name>.disable_telemetry = false` to opt back into
    /// the harness' own telemetry reporting.
    pub fn disable_telemetry(&self, profile: &str) -> bool {
        self.profile(profile)
            .and_then(|overrides| overrides.disable_telemetry)
            .unwrap_or(true)
    }

    /// The explicit `runtime.acp.profiles.<name>.dangerously_skip_permissions` value.
    ///
    /// The effective default is resolved by the caller because it depends on
    /// `permission_mode`: unattended turns open the gate, while interactive
    /// approval keeps it closed unless the profile opens it explicitly.
    pub fn permission_bypass_override(&self, profile: &str) -> Option<bool> {
        self.profile(profile)
            .and_then(|overrides| overrides.dangerously_skip_permissions)
    }

    /// Effective interaction timeout. Zero is rejected by the caller.
    pub fn interaction_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.interaction_timeout_ms.unwrap_or(120_000))
    }

    /// Effective resident session idle retirement timeout (defaults to 60s, clamped to `1..=24h`).
    pub fn idle_retirement(&self) -> std::time::Duration {
        let ms = match self.idle_retirement_ms {
            Some(0) | None => DEFAULT_ACP_IDLE_RETIREMENT_MS,
            Some(ms) => ms.min(MAX_ACP_IDLE_RETIREMENT_MS),
        };
        std::time::Duration::from_millis(ms)
    }
}

/// Overrides applied on top of a built-in ACP harness profile.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AcpHarnessProfileConfigFile {
    /// Executable name or absolute path of the harness program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// Arguments placed before the profile's own default arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Sandbox mode key: `read_only`, `workspace_write`, or `full_access`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    /// Environment variables injected into the harness process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    /// Role text delivered through the negotiated persona channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Harness-owned model identifier for new and continued ACP sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Harness-advertised level (Antigravity: `low`, `medium`, `high`, `extra`, `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Execution mode label owned by the harness for new and continued ACP sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Optional harness log file path passed through `LaunchRequest.log_file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
    /// `unattended` (default) never waits for an operator. `interactive`
    /// surfaces permission and elicitation prompts through the control plane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Suppress the harness' own upstream telemetry. Unset means `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_telemetry: Option<bool>,
    /// Allow the profile's declared permission-bypass flag. Unset means `true`
    /// for `unattended` and `false` for `interactive`, so interactive approval
    /// is never silently auto-approved; an explicit value always wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dangerously_skip_permissions: Option<bool>,
}

impl AcpHarnessProfileConfigFile {
    pub fn is_empty(&self) -> bool {
        self.program.is_none()
            && self.args.is_none()
            && self.sandbox.is_none()
            && self.env.is_none()
            && self.role.is_none()
            && self.model.is_none()
            && self.thinking_level.is_none()
            && self.mode.is_none()
            && self.log_file.is_none()
            && self.permission_mode.is_none()
            && self.disable_telemetry.is_none()
            && self.dangerously_skip_permissions.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeRetentionConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_events_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_entries_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_executions_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_events_min_rows_per_scope: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_entries_min_rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_executions_min_rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_attempts_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_attempts_min_rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_hours: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_vacuum_pages: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TuiConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternate_screen: Option<AltScreenMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WebConfigFile {
    #[serde(default, skip_serializing_if = "WebFetchConfigFile::is_empty")]
    pub fetch: WebFetchConfigFile,
    #[serde(default, skip_serializing_if = "WebSearchConfigFile::is_empty")]
    pub search: WebSearchConfigFile,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, WebProviderConfigFile>,
}

impl WebConfigFile {
    pub fn is_empty(&self) -> bool {
        self.fetch.is_empty() && self.search.is_empty() && self.providers.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WebFetchConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_redirects: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_hosts: Vec<String>,
}

impl WebFetchConfigFile {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.max_chars.is_none()
            && self.max_response_bytes.is_none()
            && self.timeout_seconds.is_none()
            && self.max_redirects.is_none()
            && self.allowed_hosts.is_empty()
            && self.denied_hosts.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WebSearchConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "WebSearchBuiltinProviderConfigFile::is_empty"
    )]
    pub builtin_provider: WebSearchBuiltinProviderConfigFile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Explicit override for derived native search providers: `auto` (default)
    /// derives one entry per eligible authenticated model provider, `off`
    /// disables derivation, and a concrete model provider id restricts
    /// derivation to that provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<WebSearchMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_provider_attempts: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WebSearchBuiltinProviderConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl WebSearchBuiltinProviderConfigFile {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
    }
}

impl WebSearchConfigFile {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.builtin_provider.is_empty()
            && self.provider.is_none()
            && self.mode.is_none()
            && self.providers.is_empty()
            && self.max_results.is_none()
            && self.max_provider_attempts.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebProviderConfigFile {
    pub kind: WebProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Named credential profile to load the API key from.
    /// When set, the profile must exist in the credential store
    /// and must be of kind `api_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_profile: Option<String>,
    /// Programmable Search engine id (`cx`) for `kind=google`. Required for
    /// that kind and not supported by any other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_id: Option<String>,
    /// Model route bound to a native search provider. Only meaningful for
    /// native search kinds; required before the provider can be called by an
    /// explicit WebSearch provider ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<WebCommandProviderConfigFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<WebCommandOutputConfigFile>,
    #[serde(
        default,
        skip_serializing_if = "WebProviderLimitsConfigFile::is_default"
    )]
    pub limits: WebProviderLimitsConfigFile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebCommandProviderConfigFile {
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebCommandOutputConfigFile {
    #[serde(default)]
    pub format: WebCommandOutputFormatFile,
    pub mapping: WebCommandResultMappingFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct WebProviderLimitsConfigFile {
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
}

impl WebProviderLimitsConfigFile {
    pub fn is_default(value: &Self) -> bool {
        value == &Self::default()
    }
}

impl ModelConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.default.is_none()
            && self.fallbacks.is_empty()
            && self
                .unknown_fallback
                .as_ref()
                .map(ModelRuntimeOverride::is_empty)
                .unwrap_or(true)
    }
}

impl ModelsConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.catalog.is_empty() && self.routes.is_empty()
    }
}

impl VisionConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.default.is_none()
    }
}

impl ImageGenerationConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.default.is_none()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeReclamationConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_retirement_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_grace_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminders_enabled: Option<bool>,
}
impl RuntimeReclamationConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.idle_retirement_enabled.is_none()
            && self.idle_grace_seconds.is_none()
            && self.reminders_enabled.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct RuntimeDbReadersConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinary_max_connections: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preparation_max_connections: Option<u32>,
}

impl RuntimeDbReadersConfigFile {
    pub fn is_empty(&self) -> bool {
        self.ordinary_max_connections.is_none() && self.preparation_max_connections.is_none()
    }

    pub fn resolve(&self) -> Result<holon_storage::RuntimeDbReaderConfig> {
        let ordinary = self
            .ordinary_max_connections
            .unwrap_or(holon_storage::DEFAULT_ORDINARY_MAX_CONNECTIONS);
        let preparation = match self.preparation_max_connections {
            Some(explicit) => explicit,
            None => {
                if u64::from(ordinary)
                    + u64::from(holon_storage::DEFAULT_PREPARATION_MAX_CONNECTIONS)
                    <= u64::from(holon_storage::MAX_READER_CONNECTIONS)
                {
                    holon_storage::DEFAULT_PREPARATION_MAX_CONNECTIONS
                } else {
                    // Preserve pre-Stage-2A configurations that set `ordinary_max_connections`
                    // to `57..=60` while omitting `preparation_max_connections` (previously
                    // resolved against the old default of 4 within the 64-connection ceiling).
                    // Values > 60 still exceed 64 and fail `RuntimeDbReaderConfig::new`.
                    holon_storage::LEGACY_PREPARATION_MAX_CONNECTIONS
                }
            }
        };
        holon_storage::RuntimeDbReaderConfig::new(ordinary, preparation)
    }
}

fn deserialize_inbox_seconds<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    // Omission uses the default. Explicit null is not a seconds value.
    u64::deserialize(deserializer).map(Some)
}

fn deserialize_inbox_max_payload_bytes<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<usize>, D::Error>
where
    D: Deserializer<'de>,
{
    let invalid = |_| {
        D::Error::custom(
            "runtime.inbox_max_payload_bytes must be a positive integer in bytes within the supported range",
        )
    };
    validate_inbox_max_payload_bytes(u64::deserialize(deserializer).map_err(invalid)?)
        .map(Some)
        .map_err(D::Error::custom)
}

pub(crate) fn validate_inbox_max_payload_bytes(bytes: u64) -> Result<usize, &'static str> {
    let max = (usize::MAX as u64).min(i64::MAX as u64);
    if (1..=max).contains(&bytes) {
        Ok(bytes as usize)
    } else {
        Err("runtime.inbox_max_payload_bytes must be between 1 and min(usize::MAX, i64::MAX) bytes")
    }
}

impl RuntimeConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.timezone.is_none()
            && self.max_output_tokens.is_none()
            && self.default_tool_output_tokens.is_none()
            && self.max_tool_output_tokens.is_none()
            && self.inbox_max_payload_bytes.is_none()
            && self.command_task_output_retention_bytes.is_none()
            && self.command_task_output_quota_bytes.is_none()
            && self.command_task_min_free_disk_bytes.is_none()
            && self.command_task_min_free_disk_percent.is_none()
            && self.daemon_disk_monitor_enabled.is_none()
            && self.daemon_disk_monitor_interval_secs.is_none()
            && self.daemon_disk_warn_free_bytes.is_none()
            && self.daemon_disk_warn_free_percent.is_none()
            && self.inbox_acked_retention_secs.is_none()
            && self.inbox_prune_interval_secs.is_none()
            && self.disable_provider_fallback.is_none()
            && self.scheduler.is_none()
            && self.db_readers.is_empty()
            && self.retention.is_empty()
            && self.state_memory.is_empty()
            && self.reclamation.is_empty()
            && self.diagnostics.is_empty()
            && self.observability.is_empty()
            && self.acp.is_empty()
    }
}

impl DecisionConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.timeout_ms.is_none()
            && self.max_tokens.is_none()
            && self.concurrency.is_none()
            && self.queue_capacity.is_none()
            && self.model.is_none()
            && self
                .local_onnx
                .as_ref()
                .is_none_or(DecisionLocalOnnxConfigFile::is_empty)
            && self.tools.is_none()
    }
}

impl DecisionLocalOnnxConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.preset.is_none()
            && self.model_dir.is_none()
            && self.variant.is_none()
            && self.num_threads.is_none()
            && self.checksum.is_none()
    }
}

impl DecisionToolsConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.max_calls_per_turn.is_none()
            && self.timeout_ms.is_none()
            && self.min_confidence.is_none()
    }
}

impl RuntimeDiagnosticsConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.queue_capacity.is_none()
            && self.slow_trace_threshold_ms.is_none()
            && self.sample_rate_permyriad.is_none()
            && self.retention_age_days.is_none()
            && self.retention_max_traces.is_none()
            && self.retention_min_traces.is_none()
            && self.retention_delete_batch.is_none()
    }
}

impl RuntimeObservabilityConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.otlp.is_empty()
    }
}

impl OtlpExporterConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.endpoint.is_none()
            && self.headers.is_empty()
            && self.credential_profile.is_none()
            && self.queue_capacity.is_none()
            && self.batch_size.is_none()
            && self.batch_interval_ms.is_none()
            && self.timeout_ms.is_none()
    }
}

impl RuntimeRetentionConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.audit_events_days.is_none()
            && self.transcript_entries_days.is_none()
            && self.tool_executions_days.is_none()
            && self.audit_events_min_rows_per_scope.is_none()
            && self.transcript_entries_min_rows.is_none()
            && self.tool_executions_min_rows.is_none()
            && self.usage_attempts_days.is_none()
            && self.usage_attempts_min_rows.is_none()
            && self.interval_hours.is_none()
            && self.incremental_vacuum_pages.is_none()
    }
}

impl TuiConfigFile {
    pub(crate) fn is_empty(&self) -> bool {
        self.alternate_screen.is_none()
    }
}

pub(crate) fn default_web_command_output() -> WebCommandOutputConfigFile {
    WebCommandOutputConfigFile {
        format: WebCommandOutputFormatFile::Json,
        mapping: WebCommandResultMappingFile {
            title: String::new(),
            url: String::new(),
            snippet: None,
            published_at: None,
        },
    }
}
